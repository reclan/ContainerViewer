//! Find in the currently filtered snapshot. Search never modifies the rows used for export.
use super::{AppWindow, ComponentHandle, LogEntry, LogState, Model, Ordering, Requests, VecModel};
use crate::{LogHit, LogRange, LogRun};
use regex::RegexBuilder;
use slint::ModelRc;

const MAX_HITS: usize = 50_000;

#[derive(Default)]
struct Results {
    hits: Vec<LogHit>,
    lines: Vec<LogRange>,
    runs: Vec<LogRun>,
    marks: Vec<i32>,
    limited: bool,
}

fn matches(
    rows: &[LogEntry],
    text: &str,
    regex: bool,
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
    let mut result = Results::default();
    let mut full = String::new();
    let mut last_mark = None;
    for (row, entry) in rows.iter().enumerate() {
        if cancelled() {
            break;
        }
        full.clear();
        full.push_str(&entry.prefix);
        full.push_str(&entry.message);
        let first_hit = result.hits.len() as i32;
        let mut line = LogRange {
            first: result.runs.len() as i32,
            ..Default::default()
        };
        for m in needle.find_iter(&full) {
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
        // One scrollbar marker per occupied band, independent of the log size.
        let band = row * 256 / rows.len();
        if line.count > 0 && Some(band) != last_mark {
            result.marks.push(first_hit);
            last_mark = Some(band);
        }
        result.lines.push(line);
        if result.limited {
            break;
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
        let model = logs.get_rows();
        let rows = model
            .as_any()
            .downcast_ref::<super::BuildRows>()
            .map(|build| build.0.clone())
            .unwrap_or_else(|| model.iter().collect());
        let current = jobs.revision.clone();
        let revision = current.load(Ordering::Relaxed);
        let weak = ui.as_weak();
        jobs.submit(move || {
            let cancelled = || current.load(Ordering::Relaxed) != revision;
            let result = matches(&rows, &query, regex, cancelled);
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
                        logs.set_runs(ModelRc::new(VecModel::from(result.runs)));
                        logs.set_ranges(ModelRc::new(VecModel::from(result.lines)));
                        logs.set_limited(result.limited);
                        logs.set_hits(ModelRc::new(VecModel::from(result.hits)));
                        logs.set_marks(ModelRc::new(VecModel::from(result.marks)));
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
            let row = rows.iter().position(|line| line == entry)?;
            Some((row as i32, hit.start))
        });
    let (row, start) = anchor.unwrap_or((-1, 0));
    logs.invoke_scan(row, start);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(message: &str) -> LogEntry {
        LogEntry {
            message: message.into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_build_steps_and_indented_output_after_blank_lines() {
        let (rows, limited) = super::super::build_rows(
            "#1 [build 1/2] RUN echo Тест\r\n\n  тест + ТЕСТ\n#1 CACHED\n#2 exporting layers",
        );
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
        assert!(super::super::build_rows("").0.is_empty());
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
