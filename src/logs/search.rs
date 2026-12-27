//! Find in the currently filtered snapshot. Search never modifies the rows used for export.
use super::{AppWindow, ComponentHandle, LogEntry, LogRows, LogState, Model, Ordering, Requests};
use crate::{LogHit, LogRange, LogRun};
use regex::RegexBuilder;
use slint::{ModelRc, SharedString};
use std::sync::Arc;

const MAX_HITS: usize = 50_000;

#[derive(Default, Debug, PartialEq)]
struct Results {
    hits: Vec<LogHit>,
    lines: Vec<LogRange>,
    runs: Vec<LogRun>,
    marks: Vec<i32>,
    limited: bool,
}

// Keep only the currently displayed result. Its read-only models share the
// same index, so an incremental scan never copies it on the UI thread.
struct Scan {
    rows: Arc<[LogEntry]>,
    query: SharedString,
    regex: bool,
    result: Results,
}

struct IndexModel<T> {
    scan: Arc<Scan>,
    select: fn(&Results) -> &[T],
}

impl<T: Clone + 'static> Model for IndexModel<T> {
    type Data = T;
    fn row_count(&self) -> usize {
        (self.select)(&self.scan.result).len()
    }
    fn row_data(&self, row: usize) -> Option<T> {
        (self.select)(&self.scan.result).get(row).cloned()
    }
    fn model_tracker(&self) -> &dyn slint::ModelTracker {
        &()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl Scan {
    fn model<T: Clone + 'static>(self: &Arc<Self>, select: fn(&Results) -> &[T]) -> ModelRc<T> {
        ModelRc::new(IndexModel {
            scan: self.clone(),
            select,
        })
    }

    // Docker tails drop old records and Buildx appends new ones. Reuse only
    // a verified contiguous overlap. A changed line ends the reusable prefix.
    fn copy_prefix(&self, rows: &[LogEntry], result: &mut Results, cancelled: &impl Fn() -> bool) {
        let Some(head) = rows.first() else { return };
        let Some(base) = self
            .rows
            .iter()
            .take_while(|_| !cancelled())
            .position(|old| old == head)
        else {
            return;
        };
        let len = self.rows[base..]
            .iter()
            .zip(rows)
            .take_while(|(a, b)| !cancelled() && a.prefix == b.prefix && a.message == b.message)
            .count();
        if len == 0 {
            return;
        }
        let lines = &self.result.lines[base..base + len];
        let first = lines[0].first;
        let last = &lines[len - 1];
        result.runs.extend_from_slice(
            &self.result.runs[first as usize..(last.first + last.count) as usize],
        );
        result.lines.extend(lines.iter().map(|line| LogRange {
            first: line.first - first,
            ..line.clone()
        }));
        let hits = &self.result.hits;
        let start = hits.partition_point(|hit| hit.row < base as i32);
        let end = hits.partition_point(|hit| hit.row < (base + len) as i32);
        result
            .hits
            .extend(hits[start..end].iter().map(|hit| LogHit {
                row: hit.row - base as i32,
                run: hit.run - first,
                ..hit.clone()
            }));
    }
}

fn scan(
    rows: &[LogEntry],
    text: &str,
    regex: bool,
    previous: Option<&Scan>,
    cancelled: impl Fn() -> bool,
) -> Result<Results, String> {
    if text.len() > 4096 {
        return Err("Query too long".into());
    }
    let pattern = if regex {
        text.to_owned()
    } else {
        regex::escape(text)
    };
    let needle = RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .size_limit(2 << 20)
        .build()
        .map_err(|e| {
            e.to_string()
                .lines()
                .last()
                .unwrap_or("Invalid pattern")
                .to_owned()
        })?;
    let previous =
        previous.filter(|old| !old.result.limited && old.result.lines.len() == old.rows.len());
    let mut result = Results::default();
    if let Some(old) = previous
        && old.regex == regex
        && old.query == text
    {
        old.copy_prefix(rows, &mut result, &cancelled);
    }
    // Extending a literal on the same immutable snapshot cannot add a hit
    // to a line that lacked its prefix. Regex edits have no such guarantee.
    let candidates = previous.filter(|old| {
        !regex
            && !old.regex
            && !old.query.is_empty()
            && text.starts_with(old.query.as_str())
            && std::ptr::eq(rows, old.rows.as_ref())
    });
    let mut full = String::new();
    let reused = result.lines.len();
    for (row, entry) in rows.iter().enumerate().skip(reused) {
        if cancelled() {
            break;
        }
        let mut line = LogRange {
            first: result.runs.len() as i32,
            ..Default::default()
        };
        if candidates.is_some_and(|old| old.result.lines[row].count == 0) {
            result.lines.push(line);
            continue;
        }
        let value = if entry.prefix.is_empty() {
            entry.message.as_str()
        } else {
            full.clear();
            full.push_str(&entry.prefix);
            full.push_str(&entry.message);
            &full
        };
        for m in needle.find_iter(value) {
            if cancelled() {
                break;
            }
            if m.is_empty() {
                continue;
            }
            if result.hits.len() == MAX_HITS {
                result.limited = true;
                break;
            }
            // If the query touches a parsed severity prefix, show the original
            // line and put the stream in the severity column for this row.
            if m.start() < entry.prefix.len() {
                line.raw = true;
            }
            let offset = if line.raw { 0 } else { entry.prefix.len() };
            let start = (m.start() - offset) as i32;
            let end = (m.end() - offset) as i32;
            // A pattern like "." needs only one painted run per line while
            // each character remains a separate destination for navigation.
            if let Some(last) = result
                .runs
                .last_mut()
                .filter(|r| line.count > 0 && r.end == start)
            {
                last.end = end;
            } else {
                result.runs.push(LogRun { start, end });
                line.count += 1;
            }
            result.hits.push(LogHit {
                row: row as i32,
                start,
                end,
                run: result.runs.len() as i32 - 1,
            });
        }
        result.lines.push(line);
        if result.limited {
            break;
        }
    }
    // Rebucket both reused and new hits when the snapshot length changes.
    let mut last_mark = None;
    for (index, hit) in result.hits.iter().enumerate() {
        let band = hit.row as usize * 256 / rows.len();
        if Some(band) != last_mark {
            result.marks.push(index as i32);
            last_mark = Some(band);
        }
    }
    Ok(result)
}

fn position(hits: &[LogHit], row: i32, start: i32) -> i32 {
    hits.binary_search_by_key(&(row, start), |hit| (hit.row, hit.start))
        .unwrap_or(0) as i32
}

pub(super) fn init(ui: &AppWindow) {
    let weak = ui.as_weak();
    let jobs = Requests::default();
    ui.global::<LogState>().on_scan(move |row, start| {
        let Some(ui) = weak.upgrade() else { return };
        let logs = ui.global::<LogState>();
        jobs.interrupt();
        let previous = logs
            .get_hits()
            .as_any()
            .downcast_ref::<IndexModel<LogHit>>()
            .map(|old| old.scan.clone());
        logs.set_hits(Default::default());
        logs.set_ranges(Default::default());
        logs.set_marks(Default::default());
        logs.set_runs(Default::default());
        logs.set_hit(0);
        logs.set_find_error(Default::default());
        logs.set_limited(false);
        let query = logs.get_find_query();
        if logs.get_build()
            && ui.global::<crate::BuildState>().get_structured()
            && !logs.get_cleared()
        {
            logs.set_rows(if query.is_empty() {
                logs.get_folded()
            } else {
                logs.get_records()
            });
        }
        logs.set_scanning(!query.is_empty());
        if query.is_empty() {
            return;
        }
        let regex = logs.get_regex();
        let rows = LogRows::snapshot(&logs.get_rows());
        let current = jobs.revision.clone();
        let revision = current.load(Ordering::Relaxed);
        let weak = ui.as_weak();
        // A regex search owns no subprocess. Detach this worker so closing
        // the window never waits for a match on a very long line to return.
        let _ = jobs.enqueue(move || {
            let cancelled = || current.load(Ordering::Relaxed) != revision;
            let result = scan(&rows, &query, regex, previous.as_deref(), cancelled);
            if cancelled() {
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if current.load(Ordering::Relaxed) != revision {
                    return;
                }
                let logs = ui.global::<LogState>();
                logs.set_scanning(false);
                match result {
                    Ok(result) => {
                        let index = position(&result.hits, row, start);
                        let scan = Arc::new(Scan {
                            rows,
                            query,
                            regex,
                            result,
                        });
                        logs.set_runs(scan.model(|r| &r.runs));
                        logs.set_ranges(scan.model(|r| &r.lines));
                        logs.set_limited(scan.result.limited);
                        logs.set_hits(scan.model(|r| &r.hits));
                        logs.set_marks(scan.model(|r| &r.marks));
                        logs.invoke_visit(index);
                    }
                    Err(message) => logs.set_find_error(message.into()),
                }
            });
        });
    });
}

// Anchor the active occurrence to its record as Docker's tail slides forward.
pub(super) fn refresh(logs: &LogState<'_>, previous: ModelRc<LogEntry>) {
    if logs.get_find_query().is_empty() {
        return;
    }
    let anchor = logs
        .get_hits()
        .row_data(logs.get_hit() as usize)
        .and_then(|hit| {
            let entry = previous.row_data(hit.row as usize)?;
            let rows = logs.get_rows();
            // Repeated Buildx output has no per-line timestamps. Prefer the
            // original occurrence when the refreshed build only grew.
            if logs.get_build() && rows.row_data(hit.row as usize).as_ref() == Some(&entry) {
                return Some((hit.row, hit.start));
            }
            let row = LogRows::snapshot(&rows)
                .iter()
                .position(|line| *line == entry)?;
            Some((row as i32, hit.start))
        });
    let (row, start) = anchor.unwrap_or((-1, 0));
    logs.invoke_scan(row, start);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(
        rows: &[LogEntry],
        query: &str,
        regex: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<Results, String> {
        scan(rows, query, regex, None, cancelled)
    }

    fn line(message: &str) -> LogEntry {
        LogEntry {
            message: message.into(),
            ..Default::default()
        }
    }

    fn indexed(rows: Arc<[LogEntry]>, query: &str, regex: bool) -> Scan {
        Scan {
            result: matches(&rows, query, regex, || false).unwrap(),
            rows,
            query: query.into(),
            regex,
        }
    }

    #[test]
    fn tail_shifts_and_appends_preserve_hits_runs_and_scrollbar_bands() {
        let rows: Arc<[_]> = [
            line("aaa aa"),
            line("blank"),
            LogEntry {
                prefix: "[AA] ".into(),
                ..line("aaa aa")
            },
            line("Ā ā Aa"),
            line("skip"),
        ]
        .into();
        for (query, regex) in [("a", false), ("^.*?aa|a|ā", true)] {
            let old = indexed(rows.clone(), query, regex);
            for shift in 0..=rows.len() {
                let mut next = rows[shift..].to_vec();
                next.push(line("new AA"));
                next.push(line("more aa"));
                for edit in [false, true] {
                    if edit {
                        next[1] = line("edited A");
                    }
                    let refreshed = scan(&next, query, regex, Some(&old), || false).unwrap();
                    assert_eq!(refreshed, matches(&next, query, regex, || false).unwrap());
                }
            }
        }
    }

    #[test]
    fn search_edits_reuse_only_compatible_complete_results() {
        let old = indexed(
            [line("a+b"), line("aaaB"), line("b"), line("é → café")].into(),
            "a+",
            false,
        );
        for (query, regex) in [
            ("a+b", false),
            ("a+b", true),
            ("a", false),
            ("b", false),
            ("café", false),
        ] {
            let edited = scan(&old.rows, query, regex, Some(&old), || false).unwrap();
            assert_eq!(edited, matches(&old.rows, query, regex, || false).unwrap());
        }
        let changed = [line("a+b"), line("a+B")];
        let edited = scan(&changed, "a+b", false, Some(&old), || false).unwrap();
        assert_eq!(edited.hits.len(), 2);
        let limited = indexed(
            [line(&"a".repeat(MAX_HITS + 1)), line("apricot")].into(),
            "a",
            false,
        );
        assert!(limited.result.limited);
        let narrowed = scan(&limited.rows, "ap", false, Some(&limited), || false).unwrap();
        assert_eq!(narrowed.hits[0].row, 1);
        assert!(!narrowed.limited);
    }

    #[test]
    fn finds_build_steps_and_indented_output_after_blank_lines() {
        let (rows, limited) = super::super::build_rows(
            "#1 [build 1/2] RUN echo Тест\r\n\n  тест + ТЕСТ\n#1 CACHED\n#2 exporting layers",
            None,
        );
        let rows = rows.unwrap();
        assert!(!limited);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[1].message, "");
        assert_eq!(rows[2].message, "  тест + ТЕСТ");
        let hits = matches(&rows, "тест", false, || false).unwrap().hits;
        assert_eq!(hits.len(), 3);
        assert_eq!((hits[1].row, hits[1].start, hits[1].end), (2, 2, 10));
        let hits = matches(&rows, r"^#\d+ (cached|exporting)", true, || false)
            .unwrap()
            .hits;
        assert_eq!(hits.iter().map(|h| h.row).collect::<Vec<_>>(), [3, 4]);
        assert!(super::super::build_rows("", None).0.unwrap().is_empty());
    }

    #[test]
    fn highlights_every_occurrence_with_exact_utf8_offsets() {
        let rows = [line("é → Café CAFÉ"), line("other"), line("café")];
        let result = matches(&rows, "café", false, || false).unwrap();
        assert_eq!(result.hits.len(), 3);
        assert_eq!(result.lines[0].count, 2);
        assert_eq!(result.lines[1].count, 0);
        assert_eq!(result.lines[2].first, 2);
        assert_eq!(result.marks, [0, 2]);
        let actual: Vec<_> = result
            .hits
            .iter()
            .map(|h| &rows[h.row as usize].message.as_str()[h.start as usize..h.end as usize])
            .collect();
        assert_eq!(actual, ["Café", "CAFÉ", "café"]);
        assert_eq!(position(&result.hits, 0, result.hits[1].start), 1);
        assert_eq!(position(&result.hits, -1, 0), 0);
    }

    #[test]
    fn distinguishes_literal_and_regex_and_handles_severity() {
        let rows = [
            LogEntry {
                prefix: "[INFO] ".into(),
                ..line("a+b (5432)")
            },
            line("aab"),
        ];
        let plain = matches(&rows, "a+b", false, || false).unwrap();
        assert_eq!(plain.hits[0].start, 0);
        assert!(!plain.lines[0].raw);
        let pattern = matches(&rows, r"^\[info\] a|\d{4}|a+b", true, || false).unwrap();
        assert_eq!(pattern.hits.len(), 3);
        assert!(pattern.lines[0].raw);
        assert_eq!(pattern.hits[1].start, 12);
        assert!(matches(&rows, "[", true, || false).is_err());
        assert!(matches(&rows, "^", true, || false).unwrap().hits.is_empty());
        assert!(matches(&rows, "a", false, || true).unwrap().hits.is_empty());
    }

    #[test]
    fn dense_queries_bound_the_size_of_the_index() {
        let result = matches(&[line(&"a".repeat(MAX_HITS + 1))], "a", false, || false).unwrap();
        assert!(result.limited);
        assert_eq!(result.hits.len(), MAX_HITS);
        assert_eq!(result.lines[0].count, 1);
        assert_eq!(
            result.runs[0],
            LogRun {
                start: 0,
                end: MAX_HITS as i32
            }
        );
    }
}
