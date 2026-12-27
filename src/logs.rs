//! Container logs and Buildx output. All CLI and file operations run off the window thread.
mod search;
mod tails;

use crate::{AppWindow, BuildState, LogEntry, LogSource, LogState, Refresh, docker};
use chrono::{DateTime, FixedOffset, Local};
use container_viewer::platform::storage;
use regex::Regex;
use slint::{ComponentHandle, Model, ModelExt, ModelRc, SharedString, VecModel};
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
    // Cursors belong to the published snapshot, including rows dropped by its
    // memory limit. The UI alone accesses this map, via the worker's reply.
    snapshot: Arc<Mutex<HashMap<SharedString, ClearPoint>>>,
    revision: Arc<AtomicUsize>,
    queue: Arc<Mutex<Queue>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
}

impl Requests {
    fn hide_history(&self) {
        self.cleared
            .borrow_mut()
            .extend(self.snapshot.lock().unwrap().drain());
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
        if let Some(worker) = self.enqueue(job) {
            self.worker.replace(Some(worker));
        }
    }

    fn enqueue(&self, job: impl FnOnce() + Send + 'static) -> Option<thread::JoinHandle<()>> {
        let mut queue = self.queue.lock().unwrap();
        queue.pending = Some(Box::new(job));
        if queue.running {
            return None;
        }
        queue.running = true;
        let shared = self.queue.clone();
        Some(thread::spawn(move || {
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
        }))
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
static LEVEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
            r#"(?ix)^(?:\[\s*|\s*)?(info|warn(?:ing)?|error|fatal|debug|trace|panic)(?:\]|:)?(?:\s+|$)
            |(?:^|[\s,{])"?(?:level|severity)"?\s*[:=]\s*"?(info|warn(?:ing)?|error|fatal|debug|trace|panic)(?:["\s,}]|$)"#,
        )
        .unwrap()
});
fn log_level(message: &str, locations: &mut regex::CaptureLocations) -> (&'static str, usize) {
    let header = &message[..message.floor_char_boundary(256)];
    let Some(found) = LEVEL.captures_read(locations, header) else {
        return ("", 0);
    };
    let ((start, stop), end) = match locations.get(1) {
        Some(prefix) => (prefix, found.end()),
        None => (locations.get(2).unwrap(), 0),
    };
    let name = &header[start..stop];
    let level = [
        "INFO", "WARN", "WARNING", "ERROR", "FATAL", "PANIC", "DEBUG", "TRACE",
    ]
    .into_iter()
    .find(|level| name.eq_ignore_ascii_case(level));
    let level = match level {
        Some("WARNING") => "WARN",
        Some(level) => level,
        None => return ("", 0),
    };
    (level, end)
}

fn save_log(path: &Path, text: &str) -> io::Result<()> {
    let mut file = storage::provider().create_log(path)?;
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
                terminal.hide_history();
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
        toggle_source(&mut items, &id);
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
                crate::desktop::provider().choose_output_file("Save logs to a new file", &name)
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
    logs.set_records(Rc::new(LogRows(rows.clone())).into());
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

pub fn refresh(ui: &AppWindow, containers: &[docker::Container], only_id: &str, reason: Refresh) {
    let logs = ui.global::<LogState>();
    let changed = activate(&logs, only_id, false);
    let Some(sources) = poll_sources(
        containers,
        only_id,
        logs.get_sources(),
        changed,
        logs.get_scanning(),
        reason,
    ) else {
        return;
    };
    // Queue the latest inventory separately from the visible snapshot. Fetch
    // applies it on resume, even if every source vanished while paused.
    if logs.get_next_sources().iter().ne(sources.iter().cloned()) {
        logs.set_next_sources(Rc::new(VecModel::from(sources)).into());
    }
    logs.invoke_fetch(changed);
}

fn all_available_selected(sources: &[LogSource]) -> bool {
    sources.iter().all(|s| s.disabled || s.selected)
}

fn toggle_source(sources: &mut [LogSource], id: &str) {
    let select_all = !all_available_selected(sources);
    for source in sources.iter_mut().filter(|s| !s.disabled) {
        if id.is_empty() {
            source.selected = select_all;
        } else if source.id == id {
            source.selected = !source.selected;
        }
    }
}

fn poll_sources(
    containers: &[docker::Container],
    only_id: &str,
    previous: ModelRc<LogSource>,
    changed: bool,
    scanning: bool,
    reason: Refresh,
) -> Option<Vec<LogSource>> {
    // A changing tail would otherwise restart a slow scan on every tick.
    // Manual refresh must work even when periodic updates are disabled.
    if reason == Refresh::Periodic && scanning && !changed {
        return None;
    }
    let previous: Vec<_> = previous.iter().collect();
    let all = changed || all_available_selected(&previous);
    let mut selected = HashSet::new();
    if !all {
        selected.extend(
            previous
                .iter()
                .filter(|c| c.selected)
                .map(|c| c.id.as_str()),
        );
    }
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
            disabled: c.logging_disabled(),
            selected: !c.logging_disabled() && (all || selected.contains(c.id.as_str())),
        })
        .collect();
    Some(sources)
}

pub fn deactivate(ui: &AppWindow) {
    let logs = ui.global::<LogState>();
    if logs.get_active() {
        logs.invoke_close_find();
        logs.set_active(false);
        logs.set_build(false);
        logs.set_global_tools(false);
        logs.invoke_fetch(true);
        // The next inventory can be slow or fail. Never describe a new page
        // using a single container's driver or the previous source selection.
        set_sources(&logs, Vec::new());
        logs.set_paused(false);
        logs.set_query(Default::default());
        logs.set_stream_index(0);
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
    let available = sources.iter().filter(|s| !s.disabled).count();
    if available == 0 && !sources.is_empty() && logs.get_finding() {
        logs.invoke_close_find();
    }
    logs.set_available_count(available as i32);
    logs.set_selection_count(selected.len() as i32);
    logs.set_selection_label(match selected.len() {
        n if n == sources.len() => "All containers".into(),
        0 if available == 0 => "Logging off".into(),
        n if n == available => "All available".into(),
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
struct LogRows(Arc<[LogEntry]>);

impl LogRows {
    fn snapshot(model: &ModelRc<LogEntry>) -> Arc<[LogEntry]> {
        model
            .as_any()
            .downcast_ref::<Self>()
            .map(|rows| rows.0.clone())
            .unwrap_or_else(|| model.iter().collect())
    }
}

impl Model for LogRows {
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

// Compare plain output in the producer. For an unchanged poll neither build
// nor drop a duplicate 250k-row model. An append shares the old prefix.
fn build_rows(output: &str, previous: Option<&[LogEntry]>) -> (Option<Arc<[LogEntry]>>, bool) {
    let old = previous.unwrap_or_default();
    let mut lines = output.lines();
    let mut tail = lines.by_ref().take(BUILD_ROW_LIMIT).peekable();
    let common = old
        .iter()
        .take_while(|row| tail.next_if_eq(&row.message.as_str()).is_some())
        .count();
    let rows = if previous.is_some() && common == old.len() && tail.peek().is_none() {
        None
    } else {
        Some(
            old[..common]
                .iter()
                .cloned()
                .chain(tail.map(|message| LogEntry {
                    message: message.into(),
                    ..Default::default()
                }))
                .collect(),
        )
    };
    (rows, lines.next().is_some())
}

fn fetch_build(ui: &AppWindow, logs: &LogState<'_>, requests: &Requests) {
    if logs.get_cleared() {
        return;
    }
    logs.invoke_interrupt();
    logs.set_loading(true);
    let reference = logs.get_only_id();
    // Switching to plain output clears the structured model and invalidates
    // earlier requests. Only plain records can survive into the next poll.
    let previous = logs
        .get_records()
        .as_any()
        .downcast_ref::<LogRows>()
        .map(|model| model.0.clone());
    let current = requests.revision.clone();
    let revision = current.load(Ordering::Relaxed);
    let weak = ui.as_weak();
    let session = docker::snapshot();
    requests.submit(move || {
        let cancelled = || current.load(Ordering::Relaxed) != revision;
        let result = session.run(|| docker::build_logs_cancellable(&reference, cancelled));
        if cancelled() {
            return;
        }
        let (output, mut notice) = match result {
            Ok(output) => (output, String::new()),
            Err(error) => (String::new(), format!("{error:#}")),
        };
        let (rows, limited) = build_rows(&output, previous.as_deref());
        if limited {
            notice =
                format!("Showing and searching only the first {BUILD_ROW_LIMIT} build log lines.");
        }
        let update = rows.map(|records| {
            let longest = records
                .iter()
                .map(|row| &row.message)
                .max_by_key(|s| s.chars().count())
                .cloned()
                .unwrap_or_default();
            (records, longest)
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
            logs.set_error(notice.into());
            let Some((records, longest)) = update else {
                return;
            };
            let previous = logs.get_rows();
            logs.set_longest(longest);
            logs.set_records(Rc::new(LogRows(records)).into());
            logs.set_rows(logs.get_records());
            search::refresh(&logs, previous);
        });
    });
}

fn fetch(ui: &AppWindow, reset: bool, requests: &Requests) {
    let logs = ui.global::<LogState>();
    if reset || !logs.get_active() {
        requests.cleared.borrow_mut().clear();
        requests.snapshot.lock().unwrap().clear();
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
        requests.snapshot.lock().unwrap().clear();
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
            (s.id, s.name, point)
        })
        .collect();
    let previous = LogRows::snapshot(&logs.get_records());
    let snapshot = requests.snapshot.clone();
    let tail = [50, 200, 500, 1000][logs.get_tail_index() as usize];
    let since = ["", "10m", "1h", "6h", "24h"][logs.get_time_index() as usize];
    logs.set_loading(true);
    let weak = ui.as_weak();
    let session = docker::snapshot();
    requests.submit(move || {
        let cancelled = || current.load(Ordering::Relaxed) != revision;
        let Some(tails::Report {
            rows,
            notice,
            points,
        }) = tails::read(&sources, cancelled, |id| {
            session.run(|| docker::logs_cancellable(id, tail, since, cancelled))
        })
        else {
            return;
        };
        // The UI only swaps a changed snapshot. Avoid walking the Slint model
        // and cloning every field on each poll (including idle containers).
        let records = (previous.as_ref() != rows.as_slice()).then(|| Arc::from(rows));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let logs = ui.global::<LogState>();
            if revision != current.load(Ordering::Relaxed) {
                return;
            }
            logs.set_loading(false);
            if logs.get_paused() || !logs.get_tracking() {
                return;
            }
            *snapshot.lock().unwrap() = points;
            logs.set_error(notice.into());
            if let Some(records) = records {
                logs.set_records(ModelRc::new(LogRows(records)));
                filter(&logs);
            }
        });
    });
}

fn filtered_rows(records: &[LogEntry], query: &str, stream: &str) -> Arc<[LogEntry]> {
    let query = query.to_lowercase();
    let mut text = String::new();
    records
        .iter()
        .filter(|row| {
            if !stream.is_empty() && row.stream != stream {
                return false;
            }
            if query.is_empty() {
                return true;
            }
            // Preserve the original Unicode lowercasing semantics. The common
            // ASCII case needs one reusable scratch buffer for the whole pass.
            text.clear();
            text.push_str(&row.prefix);
            text.push_str(&row.message);
            if text.is_ascii() {
                text.make_ascii_lowercase();
                text.contains(&query)
            } else {
                text.to_lowercase().contains(&query)
            }
        })
        .cloned()
        .collect()
}

fn filter(logs: &LogState<'_>) {
    let previous = logs.get_rows();
    let query = logs.get_query();
    let stream = ["", "stdout", "stderr"][logs.get_stream_index() as usize];
    let records = logs.get_records();
    let rows = LogRows::snapshot(&records);
    let visible = if query.is_empty() && stream.is_empty() {
        logs.set_rows(records);
        rows
    } else {
        let visible = filtered_rows(&rows, &query, stream);
        logs.set_rows(ModelRc::new(LogRows(visible.clone())));
        visible
    };
    let longest = visible
        .iter()
        .map(|r| &r.message)
        .max_by_key(|message| message.chars().count())
        .cloned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn unchanged_plain_output_is_not_published_and_edits_keep_blank_lines() {
        let (initial, limited) = build_rows("a\r\n\r\nb\n", None);
        let initial = initial.unwrap();
        assert!(!limited);
        assert!(build_rows("a\n\nb", Some(&initial)).0.is_none());
        for output in ["", "a", "a\n\nb\nc", "a\nX\nb", "A\n\nb"] {
            let update = build_rows(output, Some(&initial)).0.unwrap();
            assert_eq!(update, build_rows(output, None).0.unwrap());
        }
    }

    #[test]
    fn plain_limit_notice_can_change_without_replacing_visible_rows() {
        let full = "\n".repeat(BUILD_ROW_LIMIT);
        let (rows, limited) = build_rows(&full, None);
        let rows = rows.unwrap();
        assert!(!limited);
        assert_eq!(rows.len(), BUILD_ROW_LIMIT);
        let overflow = format!("{full}hidden");
        assert_eq!(build_rows(&overflow, Some(&rows)), (None, true));
        assert_eq!(build_rows(&full, Some(&rows)), (None, false));
    }

    #[test]
    fn disabled_sources_stay_visible_but_cannot_be_selected() {
        let inventory =
            [("api", "local"), ("db", "none"), ("worker", "loki")].map(|(name, driver)| {
                docker::Container {
                    id: name.into(),
                    name: name.into(),
                    log_driver: driver.into(),
                    ..Default::default()
                }
            });
        let poll = |count, previous| {
            poll_sources(
                &inventory[..count],
                "",
                ModelRc::new(VecModel::from(previous)),
                false,
                false,
                Refresh::Periodic,
            )
            .unwrap()
        };
        let mut sources = poll(2, Vec::<LogSource>::new());
        assert!(sources[0].selected);
        assert!(sources[1].disabled && !sources[1].selected);
        toggle_source(&mut sources, "db");
        assert!(!sources[1].selected);

        // With all readable sources selected, new containers join the feed.
        assert!(poll(3, sources.clone())[2].selected);
        toggle_source(&mut sources, "");
        assert!(!sources.iter().any(|s| s.selected));
        let mut sources = poll(3, sources);
        assert!(!sources.iter().any(|s| s.selected));
        toggle_source(&mut sources, "");
        assert!(sources[0].selected && !sources[1].selected && sources[2].selected);
        toggle_source(&mut sources, "api");
        let refreshed = poll(3, sources);
        assert!(!refreshed[0].selected && !refreshed[1].selected && refreshed[2].selected);
    }

    #[test]
    fn disabled_container_has_no_log_requests_in_either_view() {
        let db = docker::Container {
            id: "db".into(),
            log_driver: "none".into(),
            ..Default::default()
        };
        for id in ["db", ""] {
            let mut sources = poll_sources(
                std::slice::from_ref(&db),
                id,
                ModelRc::default(),
                true,
                false,
                Refresh::Navigate,
            )
            .unwrap();
            assert_eq!(sources.len(), 1);
            assert!(sources[0].disabled && !sources[0].selected);
            toggle_source(&mut sources, "");
            assert!(!sources[0].selected);
        }
    }

    #[test]
    fn polls_wait_for_search_then_resume_with_selected_ids_and_current_names() {
        let sources = ModelRc::new(VecModel::from(vec![
            LogSource {
                id: "1".into(),
                name: "old".into(),
                selected: true,
                disabled: false,
            },
            LogSource {
                id: "2".into(),
                name: "db".into(),
                selected: false,
                disabled: false,
            },
        ]));
        let inventory =
            [("1", "api"), ("2", "db"), ("3", "old")].map(|(id, name)| docker::Container {
                id: id.into(),
                name: name.into(),
                ..Default::default()
            });
        let refresh = |id: &str, scanning, reason| {
            poll_sources(&inventory, id, sources.clone(), false, scanning, reason)
        };
        for _ in 0..5 {
            assert!(refresh("", true, Refresh::Periodic).is_none());
        }
        let resumed = refresh("", false, Refresh::Periodic).unwrap();
        assert_eq!(resumed.len(), 3);
        assert_eq!(resumed[0].name, "api");
        assert!(resumed[0].selected);
        assert!(!resumed[1].selected && !resumed[2].selected);
        // F5 honours the existing selection while a search is running.
        assert_eq!(refresh("", true, Refresh::Reload).unwrap(), resumed);
        assert_eq!(refresh("1", true, Refresh::Reload).unwrap(), resumed[..1]);
        // Opening a different container supersedes even a pending global scan.
        let switched =
            poll_sources(&inventory, "2", sources, true, true, Refresh::Navigate).unwrap();
        assert_eq!(switched.len(), 1);
        assert!(switched[0].selected);
        assert_eq!(switched[0].id, "2");
    }

    #[test]
    fn dropping_the_search_queue_cancels_pending_work_without_waiting_for_a_match() {
        let jobs = Requests::default();
        let current = jobs.revision.clone();
        let revision = current.load(Ordering::Relaxed);
        let (started, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        let worker = jobs
            .enqueue(move || {
                started.send(()).unwrap();
                wait.recv_timeout(timeout).unwrap();
                assert_ne!(current.load(Ordering::Relaxed), revision);
            })
            .unwrap();
        ready.recv_timeout(timeout).unwrap();
        assert!(jobs.enqueue(|| panic!("stale job started")).is_none());
        drop(jobs);
        release.send(()).unwrap();
        worker.join().unwrap();
    }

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
            disabled: false,
        };
        let requests = Requests::default();
        for id in ["a", "b"] {
            requests
                .snapshot
                .lock()
                .unwrap()
                .insert(id.into(), ClearPoint::default());
        }
        requests.hide_history();
        let updated = [source("a", "renamed", false), source("c", "worker", true)];
        assert!(requests.retain_history_points(&updated));
        {
            let points = requests.cleared.borrow();
            assert_eq!(points.len(), 1);
            assert!(points.contains_key("a"));
        }
        requests
            .snapshot
            .lock()
            .unwrap()
            .insert("c".into(), ClearPoint::default());
        requests.hide_history();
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
    fn filters_reuse_immutable_rows_and_preserve_prefix_unicode_and_stream() {
        let records: Arc<[_]> = [
            LogEntry {
                stream: "stdout".into(),
                prefix: "[INFO] ".into(),
                message: "Ready".into(),
                ..Default::default()
            },
            LogEntry {
                stream: "stderr".into(),
                message: "НЕ ГОТОВО".into(),
                ..Default::default()
            },
        ]
        .into();
        let model = ModelRc::new(LogRows(records.clone()));
        assert!(Arc::ptr_eq(&records, &LogRows::snapshot(&model)));
        assert_eq!(&*filtered_rows(&records, "fo] re", ""), &records[..1]);
        assert_eq!(&*filtered_rows(&records, "готово", "stderr"), &records[1..]);
        assert!(filtered_rows(&records, "ready", "stderr").is_empty());
        assert_eq!(&*filtered_rows(&records, "", "stdout"), &records[..1]);
    }

    #[test]
    fn levels_keep_structured_messages_and_ignore_incidental_words() {
        let mut locations = LEVEL.capture_locations();
        let mut log_level = |message: &str| log_level(message, &mut locations);
        assert_eq!(log_level("[INFO]  Listening"), ("INFO", 8));
        assert_eq!(log_level("warning: reconnecting"), ("WARN", 9));
        assert_eq!(log_level("level=debug component=api"), ("DEBUG", 0));
        assert_eq!(log_level(r#"{"level":"error","msg":"oops"}"#), ("ERROR", 0));
        assert_eq!(log_level("GET /error 200 OK"), ("", 0));
        assert_eq!(log_level("information"), ("", 0));
    }

    #[test]
    fn export_never_replaces_a_log() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("output.log");
        save_log(&file, "first line\n")?;
        assert_eq!(
            save_log(&file, "second").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(&file)?, "first line\n");
        Ok(())
    }
}
