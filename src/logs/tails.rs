//! Bound a merged poll while its sources arrive. The Docker CLI's output
//! limit is per stream, so it cannot bound the memory used by the combined view.
use super::{ClearPoint, DateTime, LEVEL, Local, LogEntry, SharedString, docker, log_level};
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering::Relaxed},
};
use std::thread;

const ROWS: usize = 100_000;
const MIB: usize = 32;
const BYTES: usize = MIB * 1024 * 1024;

pub(super) struct Report {
    pub(super) rows: Vec<LogEntry>,
    pub(super) notice: String,
    pub(super) points: HashMap<SharedString, ClearPoint>,
}

// Each reader owns at most one CLI response. Fold it into the bounded
// snapshot before taking more work, with no queue of completed responses.
pub(super) fn read(
    sources: &[(SharedString, SharedString, ClearPoint)],
    cancelled: impl Fn() -> bool + Sync,
    fetch: impl Fn(&str) -> anyhow::Result<Vec<docker::LogLine>> + Sync,
) -> Option<Report> {
    let next = AtomicUsize::new(0);
    let combined = Mutex::new((Tails::default(), HashMap::with_capacity(sources.len())));
    let worker = || {
        while !cancelled() {
            let index = next.fetch_add(1, Relaxed);
            let Some((id, name, point)) = sources.get(index) else {
                break;
            };
            let result = catch_unwind(AssertUnwindSafe(|| fetch(id)));
            let mut guard = combined.lock().unwrap();
            if cancelled() {
                break;
            }
            let (tails, points) = &mut *guard;
            match result {
                Ok(Ok(lines)) => {
                    let cursor = tails.source(index, name, *point, lines, &cancelled);
                    points.insert(id.clone(), cursor);
                }
                Ok(Err(e)) => tails.error(index, format!("{name}: {e}")),
                Err(_) => tails.error(index, format!("{name}: failed to read logs")),
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..sources.len().min(4) {
            scope.spawn(worker);
        }
        worker();
    });
    if cancelled() {
        return None;
    }
    let (tails, points) = combined.into_inner().unwrap();
    let (rows, notice) = tails.finish();
    Some(Report {
        rows,
        notice,
        points,
    })
}

// Retain the newest line of each source before any source's second-newest.
// Break ties by UTC timestamp and stable input order, independent of timing.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Priority {
    depth: usize,
    timestamp: Reverse<SharedString>,
    sequence: Reverse<(usize, usize)>,
}

struct Entry {
    priority: Priority,
    row: LogEntry,
}

impl Entry {
    fn bytes(&self) -> usize {
        let r = &self.row;
        r.source.len()
            + r.timestamp.len()
            + r.stamp.len()
            + r.stream.len()
            + r.level.len()
            + r.prefix.len()
            + r.message.len()
    }
}

impl PartialEq for Entry {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
    }
}
impl Eq for Entry {}
impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Entry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.priority.cmp(&other.priority)
    }
}

struct Tails {
    entries: BinaryHeap<Entry>,
    cutoff: Option<Priority>,
    bytes: usize,
    row_limit: usize,
    byte_limit: usize,
    seen: usize,
    locations: regex::CaptureLocations,
    errors: Vec<(usize, String)>,
    more_errors: usize,
}

impl Default for Tails {
    fn default() -> Self {
        Self {
            entries: BinaryHeap::new(),
            cutoff: None,
            bytes: 0,
            row_limit: ROWS,
            byte_limit: BYTES,
            seen: 0,
            locations: LEVEL.capture_locations(),
            errors: Vec::new(),
            more_errors: 0,
        }
    }
}

impl Tails {
    fn source(
        &mut self,
        source: usize,
        name: &SharedString,
        mut point: ClearPoint,
        lines: Vec<docker::LogLine>,
        cancelled: impl Fn() -> bool,
    ) -> ClearPoint {
        let mut cursor = point;
        let count = lines.len();
        for (index, line) in lines.into_iter().enumerate() {
            if cancelled() {
                break;
            }
            let timestamp = DateTime::parse_from_rfc3339(&line.timestamp).ok();
            if point.hides(timestamp) {
                continue;
            }
            // Clear must include duplicates and undated lines that did not fit.
            cursor.include(timestamp);
            self.seen += 1;
            if line.message.len() + line.timestamp.len() > self.byte_limit
                || self
                    .cutoff
                    .as_ref()
                    .is_some_and(|p| count - index > p.depth)
            {
                continue;
            }
            let stamp = timestamp
                .map(|dt| dt.with_timezone(&Local).format("%H:%M:%S%.3f").to_string())
                .unwrap_or_default();
            let (level, end) = log_level(&line.message, &mut self.locations);
            let timestamp: SharedString = line.timestamp.into();
            let priority = Priority {
                depth: count - index,
                timestamp: Reverse(timestamp.clone()),
                sequence: Reverse((source, index)),
            };
            let entry = Entry {
                priority,
                row: LogEntry {
                    stage: 0,
                    source: name.clone(),
                    stamp: stamp.into(),
                    timestamp,
                    stream: line.stream.into(),
                    level: level.into(),
                    prefix: line.message[..end].into(),
                    message: line.message[end..].into(),
                },
            };
            self.push(entry);
        }
        cursor
    }

    fn push(&mut self, entry: Entry) {
        let size = entry.bytes();
        if size > self.byte_limit || self.cutoff.as_ref().is_some_and(|p| entry.priority >= *p) {
            return;
        }
        self.bytes += size;
        self.entries.push(entry);
        while self.entries.len() > self.row_limit || self.bytes > self.byte_limit {
            // A smaller late row must not slip below a previously evicted
            // one. Keep the same highest-ranked prefix for every worker order.
            let dropped = self.entries.pop().unwrap();
            self.bytes -= dropped.bytes();
            self.cutoff = Some(dropped.priority);
        }
    }

    fn error(&mut self, index: usize, message: String) {
        self.errors.push((index, message));
        self.errors.sort_unstable_by_key(|(i, _)| *i);
        if self.errors.len() > 3 {
            self.errors.pop();
            self.more_errors += 1;
        }
    }

    fn finish(self) -> (Vec<LogEntry>, String) {
        let mut entries = self.entries.into_vec();
        let mut errors: Vec<_> = self
            .errors
            .into_iter()
            .map(|(_, message)| message)
            .collect();
        if entries.len() < self.seen {
            errors.insert(0, format!(
                "Log limit reached ({ROWS} lines or {MIB} MiB). Only retained lines are filtered, searched and exported."
            ));
        }
        if self.more_errors != 0 {
            errors.push(format!("{} more", self.more_errors));
        }
        entries.sort_unstable_by(|a, b| {
            a.row
                .timestamp
                .cmp(&b.row.timestamp)
                .then(a.priority.sequence.0.cmp(&b.priority.sequence.0))
        });
        (
            entries.into_iter().map(|entry| entry.row).collect(),
            errors.join("  ·  "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(messages: &[&str]) -> Vec<docker::LogLine> {
        messages
            .iter()
            .map(|text| docker::LogLine {
                timestamp: String::new(),
                stream: "stdout".into(),
                message: (*text).into(),
            })
            .collect()
    }

    fn sources(n: usize) -> Vec<(SharedString, SharedString, ClearPoint)> {
        (0..n)
            .map(|i| {
                (
                    i.to_string().into(),
                    format!("source-{i}").into(),
                    ClearPoint::default(),
                )
            })
            .collect()
    }

    #[test]
    fn a_slow_reader_does_not_gate_the_next_sources_or_reorder_tied_lines() {
        use std::{sync::mpsc, time::Duration};
        let timeout = Duration::from_secs(5);
        let inventory = sources(12);
        let (notify, events) = mpsc::channel();
        let (send, wait): (Vec<_>, Vec<_>) = (0..4)
            .map(|_| {
                let (tx, rx) = mpsc::channel();
                (tx, Mutex::new(rx))
            })
            .unzip();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let report = thread::scope(|scope| {
            let job = scope.spawn(|| {
                read(
                    &inventory,
                    || false,
                    |id| {
                        let index = id.parse::<usize>()?;
                        peak.fetch_max(active.fetch_add(1, Relaxed) + 1, Relaxed);
                        notify.send(index)?;
                        if let Some(gate) = wait.get(index) {
                            gate.lock().unwrap().recv_timeout(timeout)?;
                        }
                        active.fetch_sub(1, Relaxed);
                        Ok(lines(&[id, id]))
                    },
                )
            });
            // Keep the first source blocked until every later read has started.
            let mut started: Vec<_> = (0..4)
                .map(|_| events.recv_timeout(timeout).unwrap())
                .collect();
            started.sort_unstable();
            assert_eq!(started, [0, 1, 2, 3]);
            for tx in &send[1..] {
                tx.send(()).unwrap();
            }
            for _ in 4..inventory.len() {
                assert!(events.recv_timeout(timeout).unwrap() >= 4);
            }
            send[0].send(()).unwrap();
            job.join().unwrap().unwrap()
        });
        assert_eq!(peak.load(Relaxed), 4);
        assert!(report.notice.is_empty());
        assert_eq!(report.points.len(), inventory.len());
        assert_eq!(report.rows.len(), inventory.len() * 2);
        for (i, row) in report.rows.iter().enumerate() {
            assert_eq!(row.message, (i / 2).to_string().as_str());
        }
    }

    #[test]
    fn cancellation_stops_dispatch_and_discards_a_partial_poll() {
        let started = AtomicUsize::new(0);
        let report = read(
            &sources(20),
            || started.load(Relaxed) > 0,
            |_| {
                started.fetch_add(1, Relaxed);
                Ok(lines(&["partial"]))
            },
        );
        assert!(report.is_none());
        assert!((1..=4).contains(&started.load(Relaxed)));
    }

    #[test]
    fn completion_order_does_not_change_truncated_rows_or_diagnostics() {
        let assemble = |order: [usize; 3]| {
            let mut tails = Tails {
                byte_limit: 19,
                ..Default::default()
            };
            for index in order {
                let message = ["c", "bbb", "aaa"][index];
                tails.source(
                    index,
                    &"x".into(),
                    ClearPoint::default(),
                    lines(&[message]),
                    || false,
                );
                assert!(tails.bytes <= 19);
                tails.error(index, format!("error {index}"));
            }
            tails.error(4, "extra".into());
            tails.finish()
        };
        let expected = assemble([0, 1, 2]);
        assert_eq!(expected, assemble([2, 1, 0]));
        assert_eq!(expected, assemble([1, 2, 0]));
        assert_eq!(expected.0.len(), 1);
        assert_eq!(expected.0[0].message, "aaa");
        assert!(
            expected
                .1
                .contains("error 0  ·  error 1  ·  error 2  ·  1 more")
        );
    }

    #[test]
    fn a_busy_source_cannot_hide_the_latest_lines_from_other_sources() {
        let mut tails = Tails {
            row_limit: 4,
            ..Default::default()
        };
        for (index, (name, messages)) in [
            ("a", &["a1", "a2", "a3"][..]),
            ("b", &["b1"][..]),
            ("c", &["c1", "c2", "c3"][..]),
        ]
        .into_iter()
        .enumerate()
        {
            tails.source(
                index,
                &name.into(),
                ClearPoint::default(),
                lines(messages),
                || false,
            );
            assert!(tails.entries.len() <= 4);
        }
        let (rows, notice) = tails.finish();
        assert!(notice.contains("limit"));
        assert_eq!(
            rows.iter().map(|r| r.message.as_str()).collect::<Vec<_>>(),
            ["a3", "b1", "c2", "c3"]
        );
        assert!(super::super::filtered_rows(&rows, "a2", "").is_empty());
        assert_eq!(super::super::filtered_rows(&rows, "c", "stdout").len(), 2);
    }

    #[test]
    fn budget_counts_utf8_and_metadata_and_rejects_oversized_rows_whole() {
        // A one-byte source, six-byte stream and two-byte message cost nine.
        let mut tails = Tails {
            byte_limit: 18,
            ..Default::default()
        };
        tails.source(
            0,
            &"a".into(),
            ClearPoint::default(),
            lines(&["α", "β", "γ"]),
            || false,
        );
        assert_eq!(tails.bytes, 18);
        tails.source(
            1,
            &"b".into(),
            ClearPoint::default(),
            lines(&["too long for a row", "δ"]),
            || false,
        );
        assert_eq!(tails.bytes, 18);
        tails.error(2, "failed".into());
        let (rows, notice) = tails.finish();
        assert!(notice.starts_with("Log limit"));
        assert!(notice.contains("failed"));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].message, "γ");
        assert_eq!(rows[1].message, "δ");
    }

    #[test]
    fn clear_survives_evicted_undated_and_equal_timestamp_lines() {
        for timestamp in ["", "2026-01-01T10:00:00.123456789Z"] {
            let poll = |point, messages: &[&str]| {
                let mut tails = Tails {
                    row_limit: 1,
                    ..Default::default()
                };
                let mut batch = lines(messages);
                for line in &mut batch {
                    line.timestamp = timestamp.into();
                }
                let point = tails.source(0, &"a".into(), point, batch, || false);
                (point, tails.finish())
            };
            let (cursor, (_, notice)) = poll(ClearPoint::default(), &["a", "b", "c"]);
            assert!(!notice.is_empty());
            let (_, (rows, notice)) = poll(cursor, &["a", "b", "c"]);
            assert!(notice.is_empty() && rows.is_empty());
            let (_, (rows, notice)) = poll(cursor, &["a", "b", "c", "d"]);
            assert!(notice.is_empty());
            assert_eq!(rows[0].message, "d");
        }
    }

    #[test]
    fn small_polls_keep_timestamp_order_and_stable_ties() {
        let mut tails = Tails::default();
        for (index, (name, stamp)) in [("a", "03"), ("b", "01"), ("c", "03")]
            .into_iter()
            .enumerate()
        {
            let mut batch = lines(&["x", "y"]);
            for line in &mut batch {
                line.timestamp = format!("2026-01-01T10:00:{stamp}Z");
            }
            tails.source(index, &name.into(), ClearPoint::default(), batch, || false);
        }
        let (rows, notice) = tails.finish();
        assert!(notice.is_empty());
        assert_eq!(
            rows.iter()
                .map(|r| format!("{}{}", r.source, r.message))
                .collect::<Vec<_>>(),
            ["bx", "by", "ax", "ay", "cx", "cy"]
        );
    }
}
