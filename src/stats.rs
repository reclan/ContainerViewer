//! Rolling resource graphs. Samples are recorded once per Docker update on the UI thread.
use crate::{
    AppWindow, Metric, View,
    docker::{Container, Stats},
    resources::{bytes, model, sparkline},
};
use chrono::{DateTime, Utc};
use slint::{ComponentHandle, Image, Model};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    fmt::Write,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(120);
const MAX_SAMPLES: usize = 120;

struct Sample {
    time: Instant,
    counters: [u64; 4],
    // CPU, memory, PID count, network RX/TX and disk read/write rates.
    values: [Option<f64>; 7],
    limit: u64,
    memory_percent: f64,
}

type History = VecDeque<Sample>;
thread_local! {
    static HISTORIES: RefCell<HashMap<String, History>> = RefCell::default();
    static STARTED: RefCell<HashMap<String, DateTime<Utc>>> = RefCell::default();
    static REVISION: Cell<u64> = const { Cell::new(0) };
}

pub fn revision() -> u64 {
    REVISION.get()
}

pub fn reset() {
    HISTORIES.with_borrow_mut(HashMap::clear);
    STARTED.with_borrow_mut(HashMap::clear);
    REVISION.set(revision().wrapping_add(1));
}

pub fn started(containers: &[Container], stats: &mut HashMap<String, Stats>) {
    let current = containers
        .iter()
        .filter(|c| c.state == "running")
        .filter_map(|c| {
            Some((
                c.id.clone(),
                DateTime::parse_from_rfc3339(&c.started).ok()?.to_utc(),
            ))
        })
        .collect::<HashMap<_, _>>();
    STARTED.with_borrow_mut(|previous| {
        if *previous == current {
            return;
        }
        // Docker can reuse the same ID after a restart. Avoid calculating
        // throughput across two different lifetimes of the same container.
        let unchanged = |id: &String| {
            previous
                .get(id)
                .is_some_and(|old| current.get(id) == Some(old))
        };
        stats.retain(|id, _| unchanged(id));
        HISTORIES.with_borrow_mut(|histories| {
            histories.retain(|id, _| unchanged(id));
        });
        *previous = current;
        REVISION.set(revision().wrapping_add(1));
    });
}

fn uptime(seconds: Option<i64>) -> String {
    match seconds {
        Some(s @ 0..60) => format!("{s}s"),
        Some(s @ 60..3600) => format!("{}m {:02}s", s / 60, s % 60),
        Some(s @ 3600..86400) => format!("{}h {:02}m", s / 3600, s / 60 % 60),
        Some(s @ 86400..) => format!("{}d {:02}h", s / 86400, s / 3600 % 24),
        _ => "—".to_owned(),
    }
}

fn append(history: &mut History, time: Instant, stats: &Stats, max_gap: Duration) {
    if history
        .back()
        .is_some_and(|p| time.duration_since(p.time) > max_gap)
    {
        history.clear();
    }
    while history.len() >= MAX_SAMPLES
        || history
            .front()
            .is_some_and(|p| time.duration_since(p.time) > WINDOW)
    {
        history.pop_front();
    }
    let counters = [stats.net_in, stats.net_out, stats.block_in, stats.block_out];
    let mut values = [None; 7];
    values[0] = stats.cpu.is_finite().then_some(stats.cpu.max(0.));
    values[1] = Some(stats.memory as f64);
    values[2] = Some(stats.pids as f64);
    if let Some(last) = history.back() {
        // Counters are cumulative. A reset or missing baseline is not a zero rate.
        let elapsed = time.duration_since(last.time).as_secs_f64();
        if elapsed > 0. {
            for (n, total) in counters.iter().enumerate() {
                values[3 + n] = total
                    .checked_sub(last.counters[n])
                    .map(|n| n as f64 / elapsed);
            }
        }
    }
    history.push_back(Sample {
        time,
        counters,
        values,
        limit: stats.limit,
        memory_percent: stats.memory_percent,
    });
}

// Both directions of an I/O chart must use the same axis.
fn ceiling(history: &History, indices: &[usize], floor: f64) -> f64 {
    let peak = history
        .iter()
        .flat_map(|s| indices.iter().filter_map(|&i| s.values[i]))
        .fold(floor, f64::max);
    let step = 10.0_f64.powf(peak.log10().floor());
    let ratio = peak / step;
    step * if ratio <= 1. {
        1.
    } else if ratio <= 2. {
        2.
    } else if ratio <= 5. {
        5.
    } else {
        10.
    }
}

// Slint colorizes these alpha masks, including when the user switches themes.
// Start a new subpath after a reset to avoid drawing invented traffic across it.
fn graph(history: &History, index: usize, scale: f64) -> Image {
    let Some(latest) = history.back() else {
        return Image::default();
    };
    let mut plot = String::new();
    let mut points = String::new();
    let mut start = 0.;
    let mut end = (0., 0.);
    for sample in history {
        let Some(value) = sample.values[index] else {
            if !points.is_empty() {
                let _ = write!(
                    plot,
                    r#"<polyline points="{points}" stroke="black" fill="none" stroke-linejoin="round"/>"#
                );
                points.clear();
            }
            continue;
        };
        let age = latest.time.duration_since(sample.time).as_secs_f64();
        let x = 317. - 314. * age / WINDOW.as_secs_f64();
        let y = 117. - 114. * (value / scale).clamp(0., 1.);
        if points.is_empty() {
            start = x;
        }
        let _ = write!(points, "{x:.2},{y:.2} ");
        end = (x, y);
    }
    if plot.is_empty() && points.is_empty() {
        return Image::default();
    }
    if !points.is_empty() {
        let (x, y) = end;
        let opacity = if index < 3 { "0.12" } else { "0.065" };
        let _ = write!(
            plot,
            r#"<polygon points="{start:.2},117 {points}{x:.2},117" opacity="{opacity}"/>
            <polyline points="{points}" fill="none" stroke="black" stroke-linejoin="round"/>
            <circle cx="{x:.2}" cy="{y:.2}" r="2.2"/>"#
        );
    }
    // Two crops preserve line weight without invoking Rust on every pane resize.
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="390" viewBox="0 0 320 390">
        <g stroke-width="2.8">{plot}</g>
        <g transform="translate(0,120) scale(1,2.25)" stroke-width="1.15">{plot}</g>
        </svg>"#
    );
    Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

fn axis(value: f64, index: usize) -> String {
    match index {
        0 => format!("{value}%"),
        1 => bytes(value as u64),
        2 => format!("{value:.0}"),
        _ => format!("{}/s", bytes(value.round() as u64)),
    }
}

fn charts(history: &History, elapsed: Option<i64>) -> Vec<Metric> {
    let Some(last) = history.back() else {
        return vec![];
    };
    let network = ceiling(history, &[3, 4], 1000.);
    let disk = ceiling(history, &[5, 6], 1000.);
    let scales = [
        ceiling(history, &[0], 0.1),
        ceiling(history, &[1], 1.),
        ceiling(history, &[2], 1.),
        network,
        network,
        disk,
        disk,
    ];
    let mut rows: Vec<_> = ["CPU", "Memory", "PIDs", "RX", "TX", "Read", "Write"]
        .into_iter()
        .enumerate()
        .map(|(i, title)| {
            let value = match (i, last.values[i]) {
                (_, None) => "—".to_owned(),
                (0, Some(v)) => format!("{v:.2}%"),
                (1, Some(v)) if last.limit > 0 => {
                    format!("{} / {}", bytes(v as u64), bytes(last.limit))
                }
                (_, Some(v)) => axis(v, i),
            };
            let detail = match i {
                // The secondary series uses its partner's scale. Keep the original
                // Docker totals available for the I/O tooltips.
                4 => format!(
                    "Received {}  ·  Sent {}",
                    bytes(last.counters[0]),
                    bytes(last.counters[1])
                ),
                6 => format!(
                    "Read {}  ·  Written {}",
                    bytes(last.counters[2]),
                    bytes(last.counters[3])
                ),
                _ => axis(scales[i], i),
            };
            let title = if i == 1 && last.limit > 0 {
                format!("Memory {:.1}%", last.memory_percent)
            } else {
                title.to_owned()
            };
            Metric {
                title: title.into(),
                value: value.into(),
                detail: detail.into(),
                graph: graph(history, i, scales[i]),
            }
        })
        .collect();
    // The compact strip and full plots always describe the same sample.
    let trend = |index: usize, color: &str| {
        let values: Vec<_> = history
            .iter()
            .skip(history.len().saturating_sub(32))
            .filter_map(|sample| sample.values[index])
            .collect();
        sparkline(&values, color)
    };
    rows.extend([
        Metric {
            title: "CPU Usage".into(),
            value: rows[0].value.clone(),
            detail: format!("{} PIDs", rows[2].value).into(),
            graph: trend(0, "#3b82f6"),
        },
        Metric {
            title: "Memory".into(),
            value: bytes(last.values[1].unwrap_or_default() as u64).into(),
            detail: format!("{} · {}", rows[1].title, rows[1].value).into(),
            graph: trend(1, "#10b981"),
        },
        Metric {
            title: "Network I/O".into(),
            value: format!("{} / {}", bytes(last.counters[0]), bytes(last.counters[1])).into(),
            detail: rows[4].detail.clone(),
            ..Default::default()
        },
        Metric {
            title: "Uptime".into(),
            value: uptime(elapsed).into(),
            detail: "Time since the last container start".into(),
            ..Default::default()
        },
    ]);
    rows
}

pub fn max_gap(interval: i32) -> Duration {
    Duration::from_secs((interval.max(5) as u64) * 2 + 2)
}

pub fn record(ui: &AppWindow, stats: &HashMap<String, Stats>) {
    let view = ui.global::<View>();
    let time = Instant::now();
    let max_gap = max_gap(view.get_interval());
    HISTORIES.with_borrow_mut(|histories| {
        histories.retain(|key, _| stats.contains_key(key));
        for (id, item) in stats {
            append(
                histories.entry(id.clone()).or_default(),
                time,
                item,
                max_gap,
            );
        }
    });
    if view.get_page() == 0 && view.get_tab() == "Stats" {
        select(ui);
    }
}

pub fn select(ui: &AppWindow) {
    let view = ui.global::<View>();
    let id = view.get_detail_key();
    let elapsed = STARTED.with_borrow(|times| {
        times
            .get(id.as_str())
            .map(|start| (Utc::now() - *start).num_seconds())
    });
    let rows =
        HISTORIES.with_borrow(|histories| histories.get(id.as_str()).map(|h| charts(h, elapsed)));
    if let Some(rows) = rows {
        view.set_charts(model(rows));
    } else if let Some(row) = view
        .get_rows()
        .iter()
        .find(|row| row.key == id && !row.running)
    {
        let status = if row.paused {
            "Container paused"
        } else {
            "Container stopped"
        };
        view.set_charts(model(vec![Metric {
            title: status.into(),
            ..Default::default()
        }]));
    } else {
        view.set_charts(Default::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarts_invalidate_pending_samples_and_only_the_affected_history() {
        reset();
        let mut containers = ["a", "b"].map(|id| Container {
            id: id.into(),
            state: "running".into(),
            started: "2026-01-01T00:00:00.001Z".into(),
            ..Default::default()
        });
        let mut stats = HashMap::new();
        started(&containers, &mut stats);
        let pending = revision();
        for c in &containers {
            stats.insert(c.id.clone(), Stats::default());
            HISTORIES.with_borrow_mut(|h| {
                h.insert(c.id.clone(), History::new());
            });
        }
        started(&containers, &mut stats);
        assert_eq!(revision(), pending);
        assert_eq!(stats.len(), 2);

        containers[0].started = "2026-01-01T00:00:00.900Z".into();
        started(&containers, &mut stats);
        assert_ne!(revision(), pending);
        assert!(!stats.contains_key("a") && stats.contains_key("b"));
        HISTORIES.with_borrow(|h| assert!(!h.contains_key("a") && h.contains_key("b")));
        reset();
    }

    #[test]
    fn uptime_uses_only_valid_start_times() {
        assert_eq!(uptime(None), "—");
        assert_eq!(uptime(Some(-2)), "—");
        assert_eq!(uptime(Some(3850)), "1h 04m");
        assert_eq!(uptime(Some(93600)), "1d 02h");
    }

    #[test]
    fn rates_respect_sample_spacing_and_resets() {
        let mut rows = History::new();
        let now = Instant::now();
        let sample = |n| Stats {
            net_in: n,
            ..Default::default()
        };
        append(&mut rows, now, &sample(100), WINDOW);
        append(
            &mut rows,
            now + Duration::from_secs(4),
            &sample(1100),
            WINDOW,
        );
        append(&mut rows, now + Duration::from_secs(6), &sample(50), WINDOW);
        assert_eq!(rows[0].values[3], None);
        assert_eq!(rows[1].values[3], Some(250.));
        assert_eq!(rows[2].values[3], None);
        assert_eq!(rows[2].values[4], Some(0.));
    }

    #[test]
    fn sample_count_bounded_and_gaps_discarded() {
        let mut rows = History::new();
        let now = Instant::now();
        for i in 0..300 {
            append(
                &mut rows,
                now + Duration::from_millis(i * 100),
                &Stats::default(),
                WINDOW,
            );
        }
        assert_eq!(rows.len(), MAX_SAMPLES);
        append(
            &mut rows,
            now + Duration::from_secs(60),
            &Stats::default(),
            Duration::from_secs(10),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].values[6], None);
    }
}
