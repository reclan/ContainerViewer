//! Rolling resource graphs. Samples are recorded once per Docker update on the UI thread.
use crate::{
    AppWindow, Metric, View,
    docker::Stats,
    resources::{bytes, model},
};
use slint::{ComponentHandle, Image, Model};
use std::{
    cell::RefCell,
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
}

pub fn reset() {
    HISTORIES.with_borrow_mut(HashMap::clear);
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

fn charts(history: &History) -> Vec<Metric> {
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
    ["CPU", "Memory", "PIDs", "RX", "TX", "Read", "Write"]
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
        .collect()
}

pub fn record(ui: &AppWindow, stats: &HashMap<String, Stats>) {
    let view = ui.global::<View>();
    let time = Instant::now();
    let max_gap = Duration::from_secs((view.get_interval().max(5) * 2 + 2) as u64);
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
    let rows = HISTORIES.with_borrow(|histories| histories.get(id.as_str()).map(charts));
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
