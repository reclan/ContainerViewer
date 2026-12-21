//! Aggregated Docker logs. All CLI and file operations run off the window thread.
use crate::{AppWindow, LogEntry, LogSource, LogState, docker};
use chrono::{DateTime, Local};
use slint::{Color, ComponentHandle, Model, VecModel};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;

const COLORS: [u32; 7] = [
    0x66d6ff, 0xbdabff, 0x64e1b4, 0xffa689, 0xf3c679, 0xf4a9e5, 0x8faeff,
];

pub fn init(ui: &AppWindow) {
    let logs = ui.global::<LogState>();
    let weak = ui.as_weak();
    let requests = Arc::new(AtomicUsize::new(0));
    logs.on_fetch(move |reset| {
        if let Some(ui) = weak.upgrade() {
            fetch(&ui, reset, requests.clone());
        }
    });
    let weak = ui.as_weak();
    logs.on_toggle_source(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let logs = ui.global::<LogState>();
        let mut items: Vec<_> = logs.get_sources().iter().collect();
        let all = items.iter().all(|c| c.selected);
        for source in &mut items {
            if id.is_empty() {
                source.selected = !all;
            } else if source.id == id {
                source.selected = !source.selected;
            }
        }
        set_sources(&logs, items);
        logs.invoke_fetch(true);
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
        let weak = ui.as_weak();
        thread::spawn(move || {
            let name = format!("docker-logs-{}.log", Local::now().format("%Y%m%d-%H%M%S"));
            let Some(path) = rfd::FileDialog::new().set_file_name(name).save_file() else {
                return;
            };
            let mut file = std::fs::OpenOptions::new();
            file.write(true).create(true).truncate(true);
            // Logs may contain credentials. Create private exports on shared machines.
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
            let result = file
                .open(path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let logs = ui.global::<LogState>();
                match result {
                    Ok(()) => logs.set_notice("Logs saved".into()),
                    Err(e) => logs.set_notice(format!("Save failed: {e}").into()),
                }
            });
        });
    });
}

pub fn refresh(ui: &AppWindow, containers: &[docker::Container], only_id: &str) {
    let logs = ui.global::<LogState>();
    let changed = !logs.get_active() || logs.get_only_id() != only_id;
    if changed {
        logs.set_active(true);
        logs.set_only_id(only_id.into());
        logs.set_query(Default::default());
        logs.set_stream_index(0);
        logs.set_paused(false);
        logs.set_notice(Default::default());
    }
    let previous: Vec<_> = logs.get_sources().iter().collect();
    let all = changed || previous.iter().all(|c| c.selected);
    let mut containers: Vec<_> = containers
        .iter()
        .filter(|c| only_id.is_empty() || c.id == only_id)
        .collect();
    containers.sort_by_key(|c| &c.name);
    let sources: Vec<_> = containers
        .iter()
        .enumerate()
        .map(|(i, c)| LogSource {
            name: c.name.as_str().into(),
            id: c.id.as_str().into(),
            tint: Color::from_argb_encoded(0xff000000 | COLORS[i % COLORS.len()]),
            selected: all || previous.iter().any(|item| item.selected && item.id == c.id),
        })
        .collect();
    if changed || sources != previous {
        set_sources(&logs, sources);
        logs.invoke_fetch(true);
    } else if !logs.get_paused() && logs.get_tracking() {
        logs.invoke_fetch(false);
    }
}

pub fn deactivate(ui: &AppWindow) {
    let logs = ui.global::<LogState>();
    if logs.get_active() {
        logs.set_active(false);
        logs.invoke_fetch(true);
    }
}

fn clear(logs: &LogState<'_>) {
    logs.set_loading(false);
    logs.set_tracking(true);
    logs.set_rows(Default::default());
    logs.set_longest(Default::default());
    logs.set_records(Default::default());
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
}

fn fetch(ui: &AppWindow, reset: bool, requests: Arc<AtomicUsize>) {
    let logs = ui.global::<LogState>();
    if reset {
        // Stop scheduling work for the previous filter or detail pane and ignore late results.
        requests.fetch_add(1, Ordering::Relaxed);
        clear(&logs);
    }
    if !logs.get_active() || logs.get_loading() || logs.get_selection_count() == 0 {
        return;
    }
    let revision = requests.load(Ordering::Relaxed);
    let sources: Vec<_> = logs
        .get_sources()
        .iter()
        .filter(|s| s.selected)
        .map(|s| (s.id.to_string(), s.name.to_string(), s.tint))
        .collect();
    let tail = [50, 200, 500, 1000][logs.get_tail_index() as usize];
    let since = ["", "10m", "1h", "6h", "24h"][logs.get_time_index() as usize];
    logs.set_loading(true);
    let weak = ui.as_weak();
    thread::spawn(move || {
        let mut rows = Vec::new();
        let mut errors = Vec::new();
        // Limit the number of simultaneous docker processes on hosts with large projects.
        for batch in sources.chunks(4) {
            if requests.load(Ordering::Relaxed) != revision {
                return;
            }
            thread::scope(|scope| {
                let workers: Vec<_> = batch
                    .iter()
                    .map(|(id, _, _)| scope.spawn(move || docker::logs(id, tail, since)))
                    .collect();
                for ((_, name, color), worker) in batch.iter().zip(workers) {
                    match worker.join() {
                        Ok(Ok(lines)) => {
                            for line in lines {
                                let stamp = DateTime::parse_from_rfc3339(&line.timestamp)
                                    .map(|dt| {
                                        dt.with_timezone(&Local)
                                            .format("%m-%d %H:%M:%S%.3f")
                                            .to_string()
                                    })
                                    .unwrap_or_default();
                                rows.push((name.clone(), *color, line, stamp));
                            }
                        }
                        Ok(Err(e)) => errors.push(format!("{name}: {e}")),
                        Err(_) => errors.push(format!("{name}: failed to read logs")),
                    }
                }
            });
        }
        // UTC timestamps from docker logs retain all nine fractional digits.
        rows.sort_by(|a, b| a.2.timestamp.cmp(&b.2.timestamp));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let logs = ui.global::<LogState>();
            if revision != requests.load(Ordering::Relaxed) {
                return;
            }
            logs.set_loading(false);
            logs.set_error(errors.join("  ·  ").into());
            let records: Vec<_> = rows
                .into_iter()
                .map(|(name, tint, line, stamp)| LogEntry {
                    source: name.into(),
                    tint,
                    stamp: stamp.into(),
                    timestamp: line.timestamp.into(),
                    stream: line.stream.into(),
                    message: line.message.into(),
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
                    && (query.is_empty() || row.message.to_lowercase().contains(&query))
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
}

fn export_text(logs: &LogState<'_>) -> String {
    let mut text = String::new();
    let timestamps = logs.get_timestamps();
    let names = logs.get_only_id().is_empty();
    for row in logs.get_rows().iter() {
        if timestamps {
            let _ = write!(text, "{} ", row.timestamp);
        }
        if names {
            let _ = write!(text, "{} ", row.source);
        }
        let _ = writeln!(text, "{} {}", row.stream, row.message);
    }
    text
}
