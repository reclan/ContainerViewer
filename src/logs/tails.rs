//! Bound a merged poll while its sources arrive. The Docker CLI's output
//! limit is per stream, so it cannot bound the memory used by the combined view.
use super::{ClearPoint, DateTime, LEVEL, Local, LogEntry, SharedString, docker, log_level};
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

const ROWS: usize = 100_000;
const MIB: usize = 32;
const BYTES: usize = MIB * 1024 * 1024;

struct Entry {
    depth: usize,
    sequence: usize,
    row: LogEntry,
}

impl Entry {
    // Prefer every source's newest line to any source's second-newest, etc.
    // Break ties by UTC timestamp, then by the original stable input order.
    fn priority(&self) -> (usize, Reverse<&str>, Reverse<usize>) {
        (
            self.depth,
            Reverse(&self.row.timestamp),
            Reverse(self.sequence),
        )
    }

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
        self.priority() == other.priority()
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
        self.priority().cmp(&other.priority())
    }
}

pub(super) struct Tails {
    entries: BinaryHeap<Entry>,
    bytes: usize,
    row_limit: usize,
    byte_limit: usize,
    seen: usize,
    locations: regex::CaptureLocations,
    errors: Vec<String>,
    more_errors: usize,
}

impl Default for Tails {
    fn default() -> Self {
        Self {
            entries: BinaryHeap::new(),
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
    pub(super) fn source(
        &mut self,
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
            if line.message.len() + line.timestamp.len() > self.byte_limit {
                continue;
            }
            let stamp = timestamp
                .map(|dt| dt.with_timezone(&Local).format("%H:%M:%S%.3f").to_string())
                .unwrap_or_default();
            let (level, end) = log_level(&line.message, &mut self.locations);
            let entry = Entry {
                depth: count - index,
                sequence: self.seen,
                row: LogEntry {
                    stage: 0,
                    source: name.clone(),
                    stamp: stamp.into(),
                    timestamp: line.timestamp.into(),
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
        if size > self.byte_limit {
            return;
        }
        self.bytes += size;
        self.entries.push(entry);
        while self.entries.len() > self.row_limit || self.bytes > self.byte_limit {
            self.bytes -= self.entries.pop().unwrap().bytes();
        }
    }

    pub(super) fn error(&mut self, message: String) {
        if self.errors.len() < 3 {
            self.errors.push(message);
        } else {
            self.more_errors += 1;
        }
    }

    pub(super) fn finish(mut self) -> (Vec<LogEntry>, String) {
        let mut entries = self.entries.into_vec();
        if entries.len() < self.seen {
            self.errors.insert(0, format!(
                "Log limit reached ({ROWS} lines or {MIB} MiB). Only retained lines are filtered, searched and exported."
            ));
        }
        if self.more_errors != 0 {
            self.errors
                .push(format!("{} more errors", self.more_errors));
        }
        entries.sort_unstable_by(|a, b| {
            a.row
                .timestamp
                .cmp(&b.row.timestamp)
                .then(a.sequence.cmp(&b.sequence))
        });
        (
            entries.into_iter().map(|entry| entry.row).collect(),
            self.errors.join("  ·  "),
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

    #[test]
    fn a_busy_source_cannot_hide_the_latest_lines_from_other_sources() {
        let mut tails = Tails {
            row_limit: 4,
            ..Default::default()
        };
        for (name, messages) in [
            ("a", &["a1", "a2", "a3"][..]),
            ("b", &["b1"][..]),
            ("c", &["c1", "c2", "c3"][..]),
        ] {
            tails.source(&name.into(), ClearPoint::default(), lines(messages), || {
                false
            });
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
            &"a".into(),
            ClearPoint::default(),
            lines(&["α", "β", "γ"]),
            || false,
        );
        assert_eq!(tails.bytes, 18);
        tails.source(
            &"b".into(),
            ClearPoint::default(),
            lines(&["too long for a row", "δ"]),
            || false,
        );
        assert_eq!(tails.bytes, 18);
        tails.error("failed".into());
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
                let point = tails.source(&"a".into(), point, batch, || false);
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
        for (name, stamp) in [("a", "03"), ("b", "01"), ("c", "03")] {
            let mut batch = lines(&["x", "y"]);
            for line in &mut batch {
                line.timestamp = format!("2026-01-01T10:00:{stamp}Z");
            }
            tails.source(&name.into(), ClearPoint::default(), batch, || false);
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
