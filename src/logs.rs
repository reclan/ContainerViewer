//! Container logs and Buildx output. All CLI and file operations run off the window thread.
mod search;

use crate::{AppWindow, BuildState, LogEntry, LogSource, LogState, docker};
use chrono::{DateTime, FixedOffset, Local};
use regex::Regex;
use slint::{ComponentHandle, Model, ModelExt, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::Path;
use std::rc::Rc;
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

// One batch may be winding down after a reset. Keep just the most recent
// replacement and never hold the queue lock while running a Docker command.
#[derive(Default)]
struct Queue {
    running: bool,
    pending: Option<Box<dyn FnOnce() + Send>>,
}

// Clearing affects the local snapshot only. Keep one cursor per source, never
// the discarded messages. A remote engine's clock may differ from our own.
#[derive(Clone, Copy, Default)]
struct ClearPoint {
    latest: Option<DateTime<FixedOffset>>,
    at_latest: usize,
    undated: usize,
}

impl ClearPoint {
    fn include(&mut self, stamp: Option<DateTime<FixedOffset>>) {
        if stamp.is_none() {
            self.undated += 1;
        } else if stamp > self.latest {
            self.latest = stamp;
            self.at_latest = 1;
        } else if stamp == self.latest {
            self.at_latest += 1;
        }
    }

    // Each poll consumes a copy, so repeated reads of the same tail stay
    // empty while additional records at the same timestamp remain visible.
    fn hides(&mut self, stamp: Option<DateTime<FixedOffset>>) -> bool {
        let count = match stamp {
            None => &mut self.undated,
            _ if stamp == self.latest => &mut self.at_latest,
            _ => return stamp < self.latest,
        };
        let hide = *count > 0;
        *count = count.saturating_sub(1);
        hide
    }
}

#[derive(Default)]
struct Requests {
    cleared: RefCell<HashMap<SharedString, ClearPoint>>,
    revision: Arc<AtomicUsize>,
    queue: Arc<Mutex<Queue>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
}

impl Requests {
    fn hide_history(
        &self,
        sources: impl Iterator<Item = LogSource>,
        records: impl Iterator<Item = LogEntry>,
    ) {
        // Rows carry display names. Resolve them against the inventory that
        // produced this snapshot, before applying any queued renames.
        let ids: HashMap<_, _> = sources.map(|s| (s.name, s.id)).collect();
        let mut points = self.cleared.borrow_mut();
        for row in records {
            if let Some(id) = ids.get(&row.source) {
                points
                    .entry(id.clone())
                    .or_default()
                    .include(DateTime::parse_from_rfc3339(&row.timestamp).ok());
            }
        }
    }

    fn retain_history_points(&self, sources: &[LogSource]) -> bool {
        let mut points = self.cleared.borrow_mut();
        if !points.is_empty() {
            // Deselected sources can be shown again. Only prune vanished IDs.
            let ids: HashSet<_> = sources.iter().map(|s| s.id.as_str()).collect();
            points.retain(|id, _| ids.contains(id.as_str()));
        }
        !points.is_empty()
    }

    fn interrupt(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.queue.lock().unwrap().pending = None;
    }

    fn submit(&self, job: impl FnOnce() + Send + 'static) {
        let mut queue = self.queue.lock().unwrap();
        queue.pending = Some(Box::new(job));
        if queue.running {
            return;
        }
        queue.running = true;
        let shared = self.queue.clone();
        self.worker.replace(Some(thread::spawn(move || {
            loop {
                let job = {
                    let mut queue = shared.lock().unwrap();
                    let Some(job) = queue.pending.take() else {
                        // Release ownership atomically with checking the slot.
                        queue.running = false;
                        return;
                    };
                    job
                };
                job();
            }
        })));
    }
}

impl Drop for Requests {
    fn drop(&mut self) {
        self.interrupt();
        // Only window teardown waits for the cancelled children to be reaped.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

// Use only an explicit level, never the stream as a severity guess. Split off
// standalone prefixes for display and keep the exact bytes for search/export.
fn log_level(message: &str) -> (&'static str, usize) {
    static LEVEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ix)^(?:\[\s*|\s*)?(info|warn(?:ing)?|error|fatal|debug|trace|panic)(?:\]|:)?(?:\s+|$)
            |(?:^|[\s,{])"?(?:level|severity)"?\s*[:=]\s*"?(info|warn(?:ing)?|error|fatal|debug|trace|panic)(?:["\s,}]|$)"#,
        )
        .unwrap()
    });
    let header = &message[..message.floor_char_boundary(256)];
    let Some(captures) = LEVEL.captures(header) else {
        return ("", 0);
    };
    let (name, end) = match captures.get(1) {
        Some(prefix) => (prefix.as_str(), captures[0].len()),
        None => (&captures[2], 0),
    };
    let level = match name.to_ascii_uppercase().as_str() {
        "INFO" => "INFO",
        "WARN" | "WARNING" => "WARN",
        "ERROR" => "ERROR",
        "FATAL" => "FATAL",
        "PANIC" => "PANIC",
        "DEBUG" => "DEBUG",
        "TRACE" => "TRACE",
        _ => return ("", 0),
    };
    (level, end)
}

fn save_log(path: &Path, text: &str) -> io::Result<()> {
    // Logs may contain credentials. Create a private file atomically and refuse
    // existing files, including symlinks and paths replaced after the chooser.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

pub fn init(ui: &AppWindow) {
    search::init(ui);
    let logs = ui.global::<LogState>();
    let weak = ui.as_weak();
    let requests = Rc::new(Requests::default());
    let cancel = requests.clone();
    logs.on_interrupt(move || {
        cancel.interrupt();
        if let Some(ui) = weak.upgrade() {
            ui.global::<LogState>().set_loading(false);
        }
    });
    let weak = ui.as_weak();
    let terminal = requests.clone();
    logs.on_clear_terminal(move || {
        if let Some(ui) = weak.upgrade() {
            let logs = ui.global::<LogState>();
            // Include records hidden by the current stream or text filter too.
            if !logs.get_build() {
                terminal.hide_history(logs.get_sources().iter(), logs.get_records().iter());
            }
            logs.set_cleared(true);
            clear(&logs);
            logs.set_notice(Default::default());
        }
    });
    let weak = ui.as_weak();
    logs.on_fetch(move |reset| {
        if let Some(ui) = weak.upgrade() {
            fetch(&ui, reset, &requests);
        }
    });
    let weak = ui.as_weak();
    logs.on_toggle_source(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let logs = ui.global::<LogState>();
        if logs.get_paused() {
            return;
        }
        let mut items: Vec<_> = logs.get_next_sources().iter().collect();
        let all = items.iter().all(|c| c.selected);
        for source in &mut items {
            if id.is_empty() {
                source.selected = !all;
            } else if source.id == id {
                source.selected = !source.selected;
            }
        }
        logs.set_next_sources(Rc::new(VecModel::from(items)).into());
        logs.set_tracking(true);
        logs.invoke_fetch(false);
    });
    let weak = ui.as_weak();
    logs.on_filter(move || {
        if let Some(ui) = weak.upgrade() {
            let logs = ui.global::<LogState>();
            logs.set_tracking(true);
            filter(&logs);
        }
    });
    let weak = ui.as_weak();
    logs.on_export_text(move || {
        weak.upgrade()
            .map(|ui| export_text(&ui.global::<LogState>()).into())
            .unwrap_or_default()
    });
    let weak = ui.as_weak();
    logs.on_save(move || {
        let Some(ui) = weak.upgrade() else { return };
        let text = export_text(&ui.global::<LogState>());
        crate::work(
            &ui,
            || {
                let name = format!("docker-logs-{}.log", Local::now().format("%Y%m%d-%H%M%S"));
                rfd::FileDialog::new()
                    .set_title("Save logs to a new file")
                    .set_file_name(name)
                    .save_file()
            },
            move |ui, path| {
                let Some(path) = path else { return };
                // A picker can outlive the selected engine. Both worker callbacks
                // run only if the original session is still active.
                crate::work(
                    ui,
                    move || save_log(&path, &text),
                    |ui, result| {
                        let logs = ui.global::<LogState>();
                        match result {
                            Ok(()) => logs.set_notice("Logs saved".into()),
                            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                                logs.set_notice("File exists. Choose a new name.".into())
                            }
                            Err(e) => logs.set_notice(format!("Save failed: {e}").into()),
                        }
                    },
                );
            },
        );
    });
}

fn activate(logs: &LogState<'_>, only_id: &str, build: bool) -> bool {
    let changed = !logs.get_active() || logs.get_only_id() != only_id || logs.get_build() != build;
    if changed {
        logs.invoke_close_find();
        logs.set_active(true);
        logs.set_build(build);
        logs.set_only_id(only_id.into());
        logs.set_query(Default::default());
        logs.set_stream_index(0);
        logs.set_paused(false);
        logs.set_notice(Default::default());
    }
    changed
}

pub fn activate_build(ui: &AppWindow, reference: &str) -> bool {
    let logs = ui.global::<LogState>();
    let changed = activate(&logs, reference, true);
    if changed {
        clear(&logs);
        logs.set_cleared(false);
    }
    changed
}

// One range per step maps the folded viewport into the full snapshot.
// Search and copy always have access to lines hidden under folded steps.
pub fn stages(ui: &AppWindow, rows: Arc<[LogEntry]>, longest: SharedString, notice: &str) {
    let logs = ui.global::<LogState>();
    logs.invoke_interrupt();
    let previous = logs.get_rows();
    let headers = ui.global::<BuildState>().get_stage_rows();
    let mut ranges = Vec::with_capacity(headers.row_count());
    let mut visible = 0;
    for (i, header) in headers.iter().enumerate() {
        let first = header.first as usize;
        let end = headers
            .row_data(i + 1)
            .map_or(rows.len(), |e| e.first as usize);
        ranges.push((visible, first));
        visible += if header.expanded { end - first } else { 1 };
    }
    logs.set_longest(longest);
    logs.set_records(Rc::new(BuildRows(rows.clone())).into());
    let folded = slint::ModelRc::new(visible.map(move |row| {
        let row = row as usize;
        let index = ranges.partition_point(|(base, _)| *base <= row) - 1;
        let (base, first) = ranges[index];
        rows[first + (row - base)].clone()
    }));
    logs.set_folded(folded);
    logs.set_rows(if logs.get_find_query().is_empty() {
        logs.get_folded()
    } else {
        logs.get_records()
    });
    logs.set_error(notice.into());
    search::refresh(&logs, previous);
}

pub fn refresh(ui: &AppWindow, containers: &[docker::Container], only_id: &str) {
    let logs = ui.global::<LogState>();
    let changed = activate(&logs, only_id, false);
    let previous: Vec<_> = logs.get_sources().iter().collect();
    let all = changed || previous.iter().all(|c| c.selected);
    let mut containers: Vec<_> = containers
        .iter()
        .filter(|c| only_id.is_empty() || c.id == only_id)
        .collect();
    containers.sort_by_key(|c| &c.name);
    let sources: Vec<_> = containers
        .iter()
        .map(|c| LogSource {
            name: c.name.as_str().into(),
            id: c.id.as_str().into(),
            selected: all || previous.iter().any(|item| item.selected && item.id == c.id),
        })
        .collect();
    // Queue the latest inventory separately from the visible snapshot. Fetch
    // applies it on resume, even if every source vanished while paused.
    if logs.get_next_sources().iter().ne(sources.iter().cloned()) {
        logs.set_next_sources(Rc::new(VecModel::from(sources)).into());
    }
    logs.invoke_fetch(changed);
}

pub fn deactivate(ui: &AppWindow) {
    let logs = ui.global::<LogState>();
    if logs.get_active() {
        logs.invoke_close_find();
        logs.set_active(false);
        logs.set_build(false);
        logs.set_global_tools(false);
        logs.invoke_fetch(true);
    }
}

pub fn clear(logs: &LogState<'_>) {
    logs.invoke_interrupt();
    logs.set_loading(false);
    logs.set_tracking(true);
    logs.set_folded(Default::default());
    logs.set_rows(Default::default());
    logs.set_records(Default::default());
    if !logs.get_find_query().is_empty() {
        logs.invoke_scan(-1, 0);
    }
    logs.set_longest(Default::default());
    logs.set_error(Default::default());
}

fn set_sources(logs: &LogState<'_>, sources: Vec<LogSource>) {
    let selected: Vec<_> = sources.iter().filter(|s| s.selected).collect();
    logs.set_selection_count(selected.len() as i32);
    logs.set_selection_label(match selected.len() {
        n if n == sources.len() => "All containers".into(),
        0 => "Select containers".into(),
        1 => selected[0].name.clone(),
        n => format!("{n} containers").into(),
    });
    logs.set_sources(Rc::new(VecModel::from(sources)).into());
    logs.set_next_sources(logs.get_sources());
}

// Buildx plain progress already includes step IDs, elapsed times and command
// output. Keep the text as-is, including indentation and blank lines. Bound
// row overhead separately from the CLI's byte limit for newline-heavy logs.
const BUILD_ROW_LIMIT: usize = 250_000;

// The model is immutable. A search worker can borrow the entire snapshot
// through its Arc without cloning every row on the UI thread per keystroke.
struct BuildRows(Arc<[LogEntry]>);

impl Model for BuildRows {
    type Data = LogEntry;
    fn row_count(&self) -> usize {
        self.0.len()
    }
    fn row_data(&self, row: usize) -> Option<LogEntry> {
        self.0.get(row).cloned()
    }
    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn build_rows(output: &str) -> (Arc<[LogEntry]>, bool) {
    let mut lines = output.lines();
    let rows = lines
        .by_ref()
        .take(BUILD_ROW_LIMIT)
        .map(|message| LogEntry {
            message: message.into(),
            ..Default::default()
        })
        .collect();
    (rows, lines.next().is_some())
}

fn fetch_build(ui: &AppWindow, logs: &LogState<'_>, requests: &Requests) {
    if logs.get_cleared() {
        return;
    }
    logs.invoke_interrupt();
    logs.set_loading(true);
    let reference = logs.get_only_id();
    let current = requests.revision.clone();
    let revision = current.load(Ordering::Relaxed);
    let weak = ui.as_weak();
    let session = docker::snapshot();
    requests.submit(move || {
        let cancelled = || current.load(Ordering::Relaxed) != revision;
        let result = session
            .run(|| docker::build_logs_cancellable(&reference, cancelled))
            .map(|output| {
                let (rows, limited) = build_rows(&output);
                let longest = rows
                    .iter()
                    .map(|row| &row.message)
                    .max_by_key(|s| s.chars().count())
                    .cloned()
                    .unwrap_or_default();
                (rows, longest, limited)
            });
        if cancelled() {
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if current.load(Ordering::Relaxed) != revision {
                return;
            }
            let logs = ui.global::<LogState>();
            logs.set_loading(false);
            let (records, longest, notice) = match result {
                Ok((rows, longest, true)) => (
                    rows,
                    longest,
                    format!(
                        "Showing and searching only the first {BUILD_ROW_LIMIT} build log lines."
                    ),
                ),
                Ok((rows, longest, false)) => (rows, longest, String::new()),
                Err(error) => (
                    Arc::default(),
                    SharedString::default(),
                    format!("{error:#}"),
                ),
            };
            logs.set_error(notice.into());
            let previous = logs.get_rows();
            if previous
                .as_any()
                .downcast_ref::<BuildRows>()
                .is_some_and(|old| old.0 == records)
            {
                return;
            }
            logs.set_longest(longest);
            logs.set_records(Rc::new(BuildRows(records)).into());
            logs.set_rows(logs.get_records());
            search::refresh(&logs, previous);
        });
    });
}

fn fetch(ui: &AppWindow, reset: bool, requests: &Requests) {
    let logs = ui.global::<LogState>();
    if reset || !logs.get_active() {
        requests.cleared.borrow_mut().clear();
        logs.set_cleared(false);
    }
    if !logs.get_active() {
        clear(&logs);
        return;
    }
    if logs.get_build() {
        if reset {
            clear(&logs);
        }
        return fetch_build(ui, &logs, requests);
    }
    if !reset && (logs.get_paused() || !logs.get_tracking()) {
        return;
    }
    let sources_changed = logs.get_next_sources().iter().ne(logs.get_sources().iter());
    if sources_changed {
        let sources = logs.get_next_sources().iter().collect::<Vec<_>>();
        logs.set_cleared(requests.retain_history_points(&sources));
        set_sources(&logs, sources);
    }
    if reset || sources_changed {
        // Stop scheduling work for the previous filter or detail pane and ignore late results.
        logs.set_paused(false);
        clear(&logs);
    }
    if logs.get_loading() || logs.get_selection_count() == 0 {
        return;
    }
    let current = requests.revision.clone();
    let revision = current.load(Ordering::Relaxed);
    let sources: Vec<_> = logs
        .get_sources()
        .iter()
        .filter(|s| s.selected)
        .map(|s| {
            let point = requests
                .cleared
                .borrow()
                .get(&s.id)
                .copied()
                .unwrap_or_default();
            (s.id.to_string(), s.name.to_string(), point)
        })
        .collect();
    let tail = [50, 200, 500, 1000][logs.get_tail_index() as usize];
    let since = ["", "10m", "1h", "6h", "24h"][logs.get_time_index() as usize];
    logs.set_loading(true);
    let weak = ui.as_weak();
    let session = docker::snapshot();
    requests.submit(move || {
        let cancelled = || current.load(Ordering::Relaxed) != revision;
        let mut rows = Vec::new();
        let mut errors = Vec::new();
        // Limit the number of simultaneous docker processes on hosts with large projects.
        for batch in sources.chunks(4) {
            if cancelled() {
                return;
            }
            thread::scope(|scope| {
                let workers: Vec<_> = batch
                    .iter()
                    .map(|(id, _, _)| {
                        scope.spawn(|| {
                            session.run(|| docker::logs_cancellable(id, tail, since, cancelled))
                        })
                    })
                    .collect();
                for ((_, name, point), worker) in batch.iter().zip(workers) {
                    let result = worker.join();
                    if cancelled() {
                        continue;
                    }
                    match result {
                        Ok(Ok(lines)) => {
                            let mut point = *point;
                            for line in lines {
                                let timestamp = DateTime::parse_from_rfc3339(&line.timestamp).ok();
                                if point.hides(timestamp) {
                                    continue;
                                }
                                let stamp = timestamp
                                    .map(|dt| {
                                        dt.with_timezone(&Local).format("%H:%M:%S%.3f").to_string()
                                    })
                                    .unwrap_or_default();
                                let severity = log_level(&line.message);
                                rows.push((name.clone(), line, stamp, severity));
                            }
                        }
                        Ok(Err(e)) => errors.push(format!("{name}: {e}")),
                        Err(_) => errors.push(format!("{name}: failed to read logs")),
                    }
                }
            });
        }
        if cancelled() {
            return;
        }
        // UTC timestamps from docker logs retain all nine fractional digits.
        rows.sort_by(|a, b| a.1.timestamp.cmp(&b.1.timestamp));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let logs = ui.global::<LogState>();
            if revision != current.load(Ordering::Relaxed) {
                return;
            }
            logs.set_loading(false);
            if logs.get_paused() || !logs.get_tracking() {
                return;
            }
            logs.set_error(errors.join("  ·  ").into());
            let records: Vec<_> = rows
                .into_iter()
                .map(|(name, line, stamp, (level, end))| LogEntry {
                    stage: 0,
                    source: name.into(),
                    stamp: stamp.into(),
                    timestamp: line.timestamp.into(),
                    stream: line.stream.into(),
                    level: level.into(),
                    prefix: line.message[..end].into(),
                    message: line.message[end..].into(),
                })
                .collect();
            if logs.get_records().iter().ne(records.iter().cloned()) {
                logs.set_records(Rc::new(VecModel::from(records)).into());
                filter(&logs);
            }
        });
    });
}

fn filter(logs: &LogState<'_>) {
    let previous = logs.get_rows();
    let query = logs.get_query().to_lowercase();
    let stream = ["", "stdout", "stderr"][logs.get_stream_index() as usize];
    if query.is_empty() && stream.is_empty() {
        logs.set_rows(logs.get_records());
    } else {
        let matches: Vec<_> = logs
            .get_records()
            .iter()
            .filter(|row| {
                (stream.is_empty() || row.stream == stream)
                    && (query.is_empty()
                        || if row.prefix.is_empty() {
                            row.message.to_lowercase().contains(&query)
                        } else {
                            format!("{}{}", row.prefix, row.message)
                                .to_lowercase()
                                .contains(&query)
                        })
            })
            .collect();
        logs.set_rows(Rc::new(VecModel::from(matches)).into());
    }
    let longest = logs
        .get_rows()
        .iter()
        .map(|r| r.message)
        .max_by_key(|message| message.chars().count())
        .unwrap_or_default();
    logs.set_longest(longest);
    search::refresh(logs, previous);
}

fn export_text(logs: &LogState<'_>) -> String {
    let mut text = String::new();
    let timestamps = logs.get_timestamps();
    let names = logs.get_only_id().is_empty();
    let rows = if logs.get_build() {
        logs.get_records()
    } else {
        logs.get_rows()
    };
    for row in rows.iter() {
        if logs.get_build() {
            let _ = writeln!(text, "{}{}", row.prefix, row.message);
            continue;
        }
        if timestamps {
            let _ = write!(text, "{} ", row.timestamp);
        }
        if names {
            let _ = write!(text, "{} ", row.source);
        }
        let _ = writeln!(text, "{} {}{}", row.stream, row.prefix, row.message);
    }
    text
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn clearing_uses_each_sources_last_timestamp_at_nanosecond_precision() {
        let first = DateTime::parse_from_rfc3339("2026-01-01T10:00:00.123456780Z").unwrap();
        let next = first + Duration::from_nanos(1);
        let later = next + Duration::from_secs(60);
        let mut alpha = ClearPoint::default();
        let mut beta = ClearPoint::default();
        alpha.include(Some(later));
        beta.include(Some(first));
        for _ in 0..2 {
            let (mut a, mut b) = (alpha, beta);
            assert!(a.hides(Some(first)));
            assert!(a.hides(Some(later)));
            assert!(b.hides(Some(first)));
            assert!(!b.hides(Some(next)));
        }
        // A second clear preserves the first boundary for an idle source.
        beta.include(Some(next));
        assert!(alpha.hides(Some(later)));
        assert!(beta.hides(Some(next)));
        assert!(!ClearPoint::default().hides(Some(first)));
    }

    #[test]
    fn inventory_changes_keep_clear_points_by_id_across_renames_and_repeated_clears() {
        let source = |id: &str, name: &str, selected| LogSource {
            id: id.into(),
            name: name.into(),
            selected,
        };
        let record = |name: &str| LogEntry {
            source: name.into(),
            timestamp: "2026-01-01T10:00:00Z".into(),
            ..Default::default()
        };
        let requests = Requests::default();
        requests.hide_history(
            [source("a", "db", true), source("b", "worker", true)].into_iter(),
            [record("db"), record("worker")].into_iter(),
        );
        let updated = [source("a", "renamed", false), source("c", "worker", true)];
        assert!(requests.retain_history_points(&updated));
        {
            let points = requests.cleared.borrow();
            assert_eq!(points.len(), 1);
            assert!(points.contains_key("a"));
        }
        requests.hide_history(updated.into_iter(), [record("worker")].into_iter());
        assert_eq!(requests.cleared.borrow().len(), 2);
        assert!(requests.retain_history_points(&[source("a", "renamed", true)]));
        assert!(!requests.retain_history_points(&[]));
    }

    #[test]
    fn clearing_skips_only_seen_duplicates_and_undated_lines() {
        let stamp = DateTime::parse_from_rfc3339("2026-01-01T10:00:00Z").ok();
        let mut point = ClearPoint::default();
        point.include(None);
        point.include(stamp);
        point.include(stamp);
        assert!(point.hides(None));
        assert!(!point.hides(None));
        assert!(point.hides(stamp));
        assert!(point.hides(stamp));
        assert!(!point.hides(stamp));
    }

    #[test]
    fn resets_serialize_batches_and_only_run_the_latest_replacement() {
        let requests = Requests::default();
        let (event, events) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let first = event.clone();
        requests.submit(move || {
            first.send(0).unwrap();
            wait.recv().unwrap();
            first.send(1).unwrap();
        });
        let timeout = Duration::from_secs(5);
        assert_eq!(events.recv_timeout(timeout), Ok(0));
        for i in 2..=50 {
            requests.interrupt();
            let next = event.clone();
            requests.submit(move || next.send(i).unwrap());
        }
        release.send(()).unwrap();
        assert_eq!(events.recv_timeout(timeout), Ok(1));
        assert_eq!(events.recv_timeout(timeout), Ok(50));
        drop(requests);
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn interrupt_invalidates_running_batch_and_drops_pending_fetch() {
        let requests = Requests::default();
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let (done, result) = mpsc::channel();
        let current = requests.revision.clone();
        let revision = current.load(Ordering::Relaxed);
        requests.submit(move || {
            started.send(()).unwrap();
            wait.recv().unwrap();
            done.send(current.load(Ordering::Relaxed) != revision)
                .unwrap();
        });
        let timeout = Duration::from_secs(5);
        ready.recv_timeout(timeout).unwrap();
        let (pending, queued) = mpsc::channel();
        requests.submit(move || pending.send(()).unwrap());
        requests.interrupt();
        assert_eq!(queued.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        release.send(()).unwrap();
        assert_eq!(result.recv_timeout(timeout), Ok(true));
    }

    #[test]
    fn levels_keep_structured_messages_and_ignore_incidental_words() {
        assert_eq!(log_level("[INFO]  Listening"), ("INFO", 8));
        assert_eq!(log_level("warning: reconnecting"), ("WARN", 9));
        assert_eq!(log_level("level=debug component=api"), ("DEBUG", 0));
        assert_eq!(log_level(r#"{"level":"error","msg":"oops"}"#), ("ERROR", 0));
        assert_eq!(log_level("GET /error 200 OK"), ("", 0));
        assert_eq!(log_level("information"), ("", 0));
    }

    #[test]
    fn export_is_private_and_never_replaces_a_file_or_symlink() -> io::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("container-viewer-log-test-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let file = dir.join("output.log");
        let link = dir.join("link.log");
        save_log(&file, "first line\n")?;
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            save_log(&file, "second").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        symlink(&file, &link)?;
        assert_eq!(
            save_log(&link, "third").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&file)?, "first line\n");
        fs::remove_file(&file)?;
        assert_eq!(
            save_log(&link, "fourth").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(!file.exists());
        fs::remove_file(link)?;
        fs::remove_dir(dir)
    }
}
