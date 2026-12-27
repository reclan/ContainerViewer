//! Read BuildKit SolveStatus events on a worker thread.
use super::{
    Build,
    cli::{self, Fields},
};
use crate::process::{Chunk, Job};
use anyhow::{Result, bail, ensure};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    process::Stdio,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default)]
pub struct BuildSteps {
    pub steps: Vec<Step>,
    pub completed: usize,
    pub cached: usize,
    /// All durations and offsets are in seconds.
    pub elapsed: Option<f64>,
    pub step_time: Option<f64>,
    pub parallel: Option<f64>,
    pub export: Option<f64>,
    pub build: Option<f64>,
    pub notice: String,
}

#[derive(Clone, Debug, Default)]
pub struct Step {
    pub id: String,
    pub title: String,
    pub inputs: Vec<String>,
    pub lines: Vec<StepLine>,
    pub offset: Option<f64>,
    pub duration: Option<f64>,
    pub cached: bool,
    pub skipped: bool,
    pub failed: bool,
    pub completed: bool,
    pub export: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StepLine {
    pub text: String,
    pub stream: &'static str,
    pub duration: Option<f64>,
}

/// For active builds pass snapshots to `update` as the command is running.
/// For a list row, skip status operations and all decoding of log bodies.
/// In either mode the caller receives the final snapshot as the return value.
pub fn read(
    build: &Build,
    active: bool,
    details: bool,
    cancelled: impl Fn() -> bool,
    update: impl FnMut(BuildSteps),
) -> Result<BuildSteps> {
    ensure!(!cancelled(), "Docker request cancelled");
    let id = cli::build_id(&build.ref_id)?;
    let mut command = super::command()?;
    ensure!(!cancelled(), "Docker request cancelled");
    let job = Job::spawn(
        command
            .args([
                "buildx",
                "history",
                "logs",
                "--progress",
                "rawjson",
                "--",
                id,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        Duration::from_secs(if active { 24 * 3600 } else { 30 }),
    )?;
    collect(job, build, active, details, cancelled, update)
}

fn collect(
    mut job: Job,
    build: &Build,
    active: bool,
    details: bool,
    cancelled: impl Fn() -> bool,
    update: impl FnMut(BuildSteps),
) -> Result<BuildSteps> {
    let mut parser = Parser {
        details,
        ..Default::default()
    };
    let mut pipes = [Vec::new(), Vec::new()];
    let mut buf = [0; 16384];
    let dirty = Cell::new(false);
    let next = Cell::new(Instant::now());
    let update = RefCell::new(update);
    loop {
        // Job polls even when both pipes go quiet. Flush the most recent batch
        // on that poll so the last progress event before a long RUN is visible.
        let chunk = job.read(&mut buf, || {
            if cancelled() {
                return true;
            }
            if active && dirty.get() && Instant::now() >= next.get() {
                dirty.set(false);
                update.borrow_mut()(parser.snapshot(build, true));
                next.set(Instant::now() + Duration::from_millis(250));
            }
            false
        })?;
        let (pipe, bytes) = match chunk {
            Some(Chunk::Stdout(bytes)) => (&mut pipes[0], bytes),
            Some(Chunk::Stderr(bytes)) => (&mut pipes[1], bytes),
            None => break,
        };
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            ensure!(
                pipe.len() + part.len() <= 8 * 1024 * 1024,
                "Buildx progress event exceeds 8 MiB."
            );
            pipe.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if parser.event(pipe)? {
                    dirty.set(true);
                }
                pipe.clear();
            }
        }
    }
    let status = job.wait(cancelled)?;
    for pipe in pipes {
        parser.event(&pipe)?;
    }
    if !status.success() {
        ensure!(
            !parser.diagnostic.is_empty(),
            "Buildx logs failed ({status})."
        );
        bail!("{}", parser.diagnostic);
    }
    let result = parser.snapshot(build, active);
    if result.steps.is_empty() {
        ensure!(!result.notice.is_empty(), "Buildx returned no step events.");
        bail!("{}", result.notice);
    }
    Ok(result)
}

#[derive(Default)]
struct Parser {
    details: bool,
    indexes: HashMap<String, usize>,
    vertices: Vec<Vertex>,
    budget: Budget,
    diagnostic: String,
    malformed: bool,
}

#[derive(Default)]
struct Vertex {
    step: Step,
    times: Span,
    error: String,
    // A status identifies a sub-operation within one vertex. The same id
    // on another vertex describes a separate operation.
    operations: HashMap<String, Operation>,
    pending: [Option<Pending>; 2],
}

struct Pending {
    line: usize,
    bytes: Vec<u8>,
}

struct Operation {
    line: usize,
    times: Span,
    name: String,
}

// Limit what we retain, not the length of a live build. Even after the
// displayed log is full, keep reading vertex completions and computing times.
#[derive(Default)]
struct Budget {
    bytes: usize,
    lines: usize,
    truncated: bool,
}

impl Budget {
    fn take(&mut self, bytes: usize, lines: usize) -> bool {
        if self.bytes + bytes > 32 * 1024 * 1024 || self.lines + lines > 250_000 {
            self.truncated = true;
            return false;
        }
        self.bytes += bytes;
        self.lines += lines;
        true
    }
}

impl Parser {
    fn diagnose(&mut self, message: &str) {
        if !message.trim().is_empty() && self.diagnostic.len() < 4096 {
            if !self.diagnostic.is_empty() {
                self.diagnostic.push('\n');
            }
            self.diagnostic.push_str(&cli::diagnostic(message));
        }
    }

    fn index(&mut self, id: &str) -> Result<usize> {
        if let Some(index) = self.indexes.get(id) {
            return Ok(*index);
        }
        ensure!(
            self.vertices.len() < 10_000 && id.len() <= 256,
            "Too many or invalid Buildx step identifiers."
        );
        let index = self.vertices.len();
        self.indexes.insert(id.to_owned(), index);
        let mut vertex = Vertex::default();
        vertex.step.id = id.to_owned();
        self.vertices.push(vertex);
        Ok(index)
    }

    /// SolveStatus is newline-delimited JSON. The CLI can interleave its own
    /// diagnostics with events on stderr, including on successful commands.
    fn event(&mut self, line: &[u8]) -> Result<bool> {
        let line = line.trim_ascii();
        if line.is_empty() {
            return Ok(false);
        }
        let Ok(data) = serde_json::from_slice::<Value>(line) else {
            if line.starts_with(b"{") {
                self.malformed = true;
            } else {
                self.diagnose(&String::from_utf8_lossy(line));
            }
            return Ok(false);
        };
        self.diagnose(data.s("error"));
        let mut changed = false;
        for value in data.list("vertexes") {
            let id = value.s("digest");
            if id.is_empty() {
                self.malformed = true;
                continue;
            }
            let index = self.index(id)?;
            self.vertices[index].update(value, &mut self.budget);
            changed = true;
        }
        if !self.details || self.budget.truncated {
            return Ok(changed);
        }
        for key in ["statuses", "logs", "warnings"] {
            for value in data.list(key) {
                let id = value.s("vertex");
                if id.is_empty() {
                    if key == "warnings" {
                        if let Some(text) = warning(value) {
                            self.diagnose(&text);
                        }
                    } else {
                        self.malformed = true;
                    }
                    continue;
                }
                let index = self.index(id)?;
                let vertex = &mut self.vertices[index];
                changed = true;
                match key {
                    "statuses" => vertex.operation(value, &mut self.budget),
                    "logs" => match BASE64_STANDARD.decode(value.s("data")) {
                        Ok(bytes) => vertex.log(value.count("stream"), &bytes, &mut self.budget),
                        Err(_) => self.malformed = true,
                    },
                    _ => match warning(value) {
                        Some(text) => vertex.message("warning", &text, &mut self.budget),
                        None => self.malformed = true,
                    },
                }
                if self.budget.truncated {
                    return Ok(changed);
                }
            }
        }
        Ok(changed)
    }
}

fn warning(value: &Value) -> Option<String> {
    let mut parts = Vec::new();
    for part in std::iter::once(&value["short"]).chain(value.list("detail")) {
        if let Some(encoded) = part.as_str() {
            let decoded = BASE64_STANDARD.decode(encoded).ok()?;
            parts.push(String::from_utf8_lossy(&decoded).into_owned());
        }
    }
    Some(parts.join("\n"))
}

impl Vertex {
    fn update(&mut self, value: &Value, budget: &mut Budget) {
        self.times.update(value);
        let name = value.s("name");
        if !name.is_empty() && self.step.title != name {
            self.step.export = is_export(name);
            if budget.take(name.len(), 0) {
                self.step.title = cli::strip_ansi(name);
            }
        }
        if !value.list("inputs").is_empty() && self.step.inputs.is_empty() {
            for input in value.list("inputs").iter().filter_map(Value::as_str) {
                if !budget.take(input.len() + size_of::<String>(), 0) {
                    break;
                }
                self.step.inputs.push(input.to_owned());
            }
        }
        let error = value.s("error");
        if !error.is_empty() && error != self.error {
            self.step.failed = true;
            if budget.take(error.len(), error.lines().count()) {
                self.error = cli::strip_ansi(error);
            }
        }
        self.step.skipped |= value["skipped"] == true;
        self.step.cached = !self.step.skipped
            && !self.step.failed
            && value["cached"].as_bool().unwrap_or(self.step.cached);
        self.step.completed = self.times.end.is_some();
    }

    fn operation(&mut self, value: &Value, budget: &mut Budget) {
        let name = value.s("name");
        let mut id = value.s("id");
        if id.is_empty() {
            id = name;
        }
        if id.is_empty() {
            return;
        }
        if !self.operations.contains_key(id) {
            if !budget.take(id.len(), 1) {
                return;
            }
            self.operations.insert(
                id.to_owned(),
                Operation {
                    line: self.step.lines.len(),
                    times: Span::default(),
                    name: String::new(),
                },
            );
            self.step.lines.push(StepLine {
                stream: "status",
                ..Default::default()
            });
        }
        let op = self.operations.get_mut(id).unwrap();
        op.times.update(value);
        let line = &mut self.step.lines[op.line];
        // Some versions supply an action and a digest separately. Others
        // include the full operation ("transferring context:") in the id.
        if !name.is_empty()
            && !id.starts_with(name)
            && op.name != name
            && budget.take(name.len(), 0)
        {
            op.name = cli::strip_ansi(name);
        }
        line.text = if op.name.is_empty() {
            cli::strip_ansi(id)
        } else {
            format!("{} {}", op.name, cli::strip_ansi(id))
        };
        let current = value.count("current");
        let total = value.count("total");
        if total > 0 {
            line.text.push_str(&format!(" {current} / {total}"));
        } else if current > 0 {
            line.text.push_str(&format!(" {current}"));
        }
        line.duration = op.times.duration();
    }

    fn message(&mut self, stream: &'static str, text: &str, budget: &mut Budget) {
        for line in text.lines() {
            if !budget.take(line.len(), 1) {
                break;
            }
            self.step.lines.push(StepLine {
                text: cli::strip_ansi(line),
                stream,
                duration: None,
            });
        }
    }

    fn log(&mut self, stream: usize, data: &[u8], budget: &mut Budget) {
        let stderr = stream == 2;
        let pending = &mut self.pending[usize::from(stderr)];
        // UTF-8 code points and ANSI escapes can both straddle chunks. Keep
        // bytes per stream, reserving the row at the start of each line.
        for part in data.split_inclusive(|&b| b == b'\n') {
            if !budget.take(part.len(), usize::from(pending.is_none())) {
                break;
            }
            let open = pending.get_or_insert_with(|| {
                let line = self.step.lines.len();
                self.step.lines.push(StepLine {
                    stream: if stderr { "stderr" } else { "stdout" },
                    ..Default::default()
                });
                Pending {
                    line,
                    bytes: Vec::new(),
                }
            });
            open.bytes.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.step.lines[open.line].text = log_text(&open.bytes);
                *pending = None;
            }
        }
    }
}

fn log_text(bytes: &[u8]) -> String {
    cli::strip_ansi(String::from_utf8_lossy(bytes).trim_end_matches(['\r', '\n']))
}

fn is_export(title: &str) -> bool {
    let action = title
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(title, |(_, action)| action);
    action.starts_with("exporting ") || action.starts_with("pushing manifest")
}

// Compare and subtract integer nanoseconds before converting to seconds.
// Epoch timestamps as floats lose precision for short cached vertices.
fn timestamp(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()?
        .timestamp_nanos_opt()
}

fn seconds(start: i64, end: i64) -> Option<f64> {
    (end >= start).then(|| end.abs_diff(start) as f64 / 1e9)
}

#[derive(Clone, Copy, Default)]
struct Span {
    start: Option<i64>,
    end: Option<i64>,
}

impl Span {
    fn update(&mut self, value: &Value) {
        if let Some(start) = timestamp(value.s("started")) {
            // BuildKit can reuse a digest for a later execution interval.
            // Its new start must not pair with the previous completion.
            if self.end.is_some_and(|end| start > end) {
                self.end = None;
            }
            self.start = Some(start);
        }
        self.end = timestamp(value.s("completed")).or(self.end);
    }

    fn duration(self) -> Option<f64> {
        seconds(self.start?, self.end?)
    }
}

impl Parser {
    fn snapshot(&self, build: &Build, active: bool) -> BuildSteps {
        let now = active.then(|| Utc::now().timestamp_nanos_opt()).flatten();
        let origin = timestamp(&build.created)
            .or_else(|| self.vertices.iter().filter_map(|v| v.times.start).min());
        let finish = timestamp(&build.completed)
            .or(now)
            .or_else(|| self.vertices.iter().filter_map(|v| v.times.end).max());
        let mut out = BuildSteps {
            elapsed: Span {
                start: origin,
                end: finish,
            }
            .duration(),
            notice: self.diagnostic.clone(),
            ..Default::default()
        };
        for (condition, message) in [
            (self.malformed, "Some Buildx events could not be decoded."),
            (
                self.budget.truncated,
                "Log truncated at 32 MiB or 250,000 lines.",
            ),
        ] {
            if condition {
                if !out.notice.is_empty() {
                    out.notice.push(' ');
                }
                out.notice.push_str(message);
            }
        }

        let mut vertices: Vec<_> = self.vertices.iter().collect();
        vertices.sort_by_key(|v| (v.times.start.is_none(), v.times.start));
        let mut edges = Vec::new();
        for vertex in vertices {
            let mut step = vertex.step.clone();
            if step.title.is_empty() {
                step.title.clone_from(&step.id);
            }
            for open in vertex.pending.iter().flatten() {
                step.lines[open.line].text = log_text(&open.bytes);
            }
            if self.details {
                step.lines.extend(vertex.error.lines().map(|text| StepLine {
                    stream: "error",
                    text: text.to_owned(),
                    duration: None,
                }));
            }
            let span = vertex.times;
            step.offset = origin
                .zip(span.start)
                .and_then(|(base, start)| seconds(base, start));
            step.duration = span.duration();
            if let (Some(start), Some(end), Some(duration)) = (span.start, span.end, step.duration)
            {
                *out.step_time.get_or_insert(0.) += duration;
                let export = i32::from(step.export);
                edges.push((start, 1, export));
                edges.push((end, -1, -export));
            } else if let (Some(start), None, Some(now)) = (span.start, span.end, now)
                && !step.skipped
                && !step.failed
            {
                step.duration = seconds(start, now);
            }
            out.completed += usize::from(step.completed);
            out.cached += usize::from(step.cached);
            out.steps.push(step);
        }

        // Sweep completed vertex intervals once. Count the union of exports
        // and the wall time with two or more concurrent steps. Nested
        // operations like "exporting layers" never enter the sweep.
        edges.sort_unstable();
        if let Some(&(mut previous, _, _)) = edges.first() {
            let (mut running, mut exporting) = (0, 0);
            let mut parallel = 0.;
            for (time, change, export_change) in edges {
                let dt = time.abs_diff(previous) as f64 / 1e9;
                if running >= 2 {
                    parallel += dt;
                }
                if exporting > 0 {
                    *out.export.get_or_insert(0.) += dt;
                }
                running += change;
                exporting += export_change;
                previous = time;
            }
            out.parallel = Some(parallel);
            out.build = out
                .elapsed
                .zip(out.export)
                .filter(|(elapsed, export)| elapsed >= export)
                .map(|(elapsed, export)| elapsed - export);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(unix)]
    use std::process::Command;

    fn parse(event: Value) -> BuildSteps {
        let mut parser = Parser {
            details: true,
            ..Parser::default()
        };
        parser.event(event.to_string().as_bytes()).unwrap();
        parser.snapshot(&Build::default(), false)
    }

    #[test]
    fn unique_vertices_and_operations_contribute_to_separate_totals() {
        let result = parse(json!({
            "vertexes": [
                {"digest":"a", "name":"[runtime 1/2] RUN make", "inputs":["b"]},
                {"digest":"b", "name":"[runtime 2/2] COPY --from=builder /bin /bin", "cached":true,
                    "started":"2026-01-01T00:00:00Z", "completed":"2026-01-01T00:00:00Z"},
                {"digest":"c", "name":"exporting to image", "started":"2026-01-01T00:00:02Z",
                    "completed":"2026-01-01T00:00:07Z"},
                {"digest":"d", "name":"exporting cache", "started":"2026-01-01T00:00:04Z",
                    "completed":"2026-01-01T00:00:08Z"},
                {"digest":"a", "started":"2026-01-01T00:00:01Z"},
                {"digest":"a", "completed":"2026-01-01T00:00:05Z"},
                {"digest":"a", "completed":"2026-01-01T00:00:05Z"}
            ],
            "statuses": [
                {"vertex":"c", "id":"exporting layers", "started":"2026-01-01T00:00:02Z"},
                {"vertex":"c", "id":"exporting layers", "completed":"2026-01-01T00:00:05Z"},
                {"vertex":"d", "id":"exporting layers", "started":"2026-01-01T00:00:04Z",
                 "completed":"2026-01-01T00:00:07.124Z"}
            ]
        }));
        assert_eq!(result.steps.len(), 4);
        assert_eq!((result.completed, result.cached), (4, 1));
        assert_eq!(result.steps[0].id, "b");
        assert_eq!(result.steps[1].inputs, ["b"]);
        assert_eq!(result.steps[1].title, "[runtime 1/2] RUN make");
        assert_eq!(result.steps[1].offset, Some(1.0));
        assert_eq!(result.steps[2].lines.len(), 1);
        assert_eq!(result.steps[2].lines[0].text, "exporting layers");
        assert_eq!(result.steps[2].lines[0].duration, Some(3.0));
        assert_eq!(result.steps[3].lines[0].duration, Some(3.124));
        assert_eq!(result.step_time, Some(13.0));
        assert_eq!(result.parallel, Some(5.0));
        assert_eq!(result.export, Some(6.0));
        assert_eq!(result.build, Some(2.0));
    }

    #[test]
    fn restarting_a_digest_keeps_progress_and_drops_the_stale_completion() {
        let result = parse(json!({
            "vertexes":[
                {"digest":"a","name":"[stage 1/2] RUN [ -e file ] exporting data",
                 "started":"2026-01-01T00:00:00Z","completed":"2026-01-01T00:00:01Z"},
                {"digest":"a","started":"2026-01-01T00:00:02Z"}
            ],
            "statuses":[
                {"vertex":"a","id":"sha256:123","name":"extracting","current":8,"total":10},
                {"vertex":"a","id":"sha256:123","current":9,"total":10},
                {"vertex":"a","id":"transferring context:","name":"transferring","current":56}
            ]
        }));
        let step = &result.steps[0];
        assert!(!step.completed && !step.export);
        assert_eq!(step.duration, None);
        assert_eq!(step.lines[0].text, "extracting sha256:123 9 / 10");
        assert_eq!(step.lines[1].text, "transferring context: 56");
    }

    #[test]
    fn logs_reassemble_bytes_per_stream_and_preserve_the_final_line() {
        let result = parse(json!({
            "vertexes":[
                {"digest":"a", "error":"failed to build"},
                {"digest":"a", "error":"failed to build"},
                {"digest":"b", "cached":true, "skipped":true}
            ],
            "logs":[
                {"vertex":"a", "stream":1, "data":BASE64_STANDARD.encode(b"\x1b[31m\xd0")},
                {"vertex":"a", "stream":2, "data":BASE64_STANDARD.encode("details\n")},
                {"vertex":"b", "stream":1, "data":BASE64_STANDARD.encode("different")},
                {"vertex":"a", "stream":1, "data":BASE64_STANDARD.encode(b"\xaf\x1b[0m\r\n\nlast")}
            ],
            "warnings":[{"vertex":"a", "short":"bm90ZQ==", "detail":["Ym9keQ=="]}]
        }));
        let lines: Vec<_> = result.steps[0]
            .lines
            .iter()
            .map(|line| (line.stream, line.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                ("stdout", "Я"),
                ("stderr", "details"),
                ("stdout", ""),
                ("stdout", "last"),
                ("warning", "note"),
                ("warning", "body"),
                ("error", "failed to build")
            ]
        );
        assert!(result.steps[0].failed);
        assert_eq!(result.steps[1].lines[0].text, "different");
        assert!(result.steps[1].skipped && !result.steps[1].cached);
        assert_eq!(result.cached, 0);
        assert!(
            result.elapsed.is_none() && result.parallel.is_none() && result.step_time.is_none()
        );
    }

    #[test]
    fn limited_or_corrupt_logs_do_not_hide_later_completions() {
        let mut parser = Parser {
            details: true,
            ..Default::default()
        };
        parser.budget.lines = 249_999;
        parser
            .event(br#"{"logs":[{"vertex":"a","data":"???"},{"vertex":"a","data":"YQpiCg=="}]}"#)
            .unwrap();
        parser.event(br#"{"vertexes":[{"digest":"a","started":"2026-02-01T00:00:00.000000007Z","completed":"2026-02-01T00:00:00.000000009Z"}]}"#).unwrap();
        let result = parser.snapshot(
            &Build {
                created: "2026-02-01T00:00:00Z".into(),
                completed: "2026-02-01T00:00:01Z".into(),
                ..Build::default()
            },
            false,
        );
        assert_eq!(result.steps[0].lines.len(), 1);
        assert_eq!(result.steps[0].offset, Some(7e-9));
        assert_eq!(result.steps[0].duration, Some(2e-9));
        assert_eq!(result.elapsed, Some(1.0));
        assert_eq!(result.completed, 1);
        assert!(result.notice.contains("truncated") && result.notice.contains("decoded"));
    }

    #[cfg(unix)]
    fn job(script: &str) -> Job {
        Job::spawn(
            Command::new("/bin/sh")
                .args(["-c", script])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            Duration::from_secs(4),
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn pipe_diagnostics_and_exit_status_are_independent_from_json_events() {
        let done = job(r#"echo 'warning from Buildx' >&2
            printf '%s' '{"vertexes":[{"digest":"a"}]}' >&2
            printf '%s' '{"vertexes":[{"digest":"b"}]}'"#);
        let result = collect(
            done,
            &Build::default(),
            false,
            false,
            || false,
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(result.steps.len(), 2);
        assert_eq!(result.notice, "warning from Buildx");

        let failed = job(r#"echo '{"vertexes":[{"digest":"a"}]}' >&2
            echo 'error connecting to ssh://test:private@host' >&2
            exit 1"#);
        let error = collect(
            failed,
            &Build::default(),
            false,
            true,
            || false,
            |_| panic!(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "error connecting to [redacted URI]");
    }

    #[cfg(unix)]
    #[test]
    fn active_builds_publish_before_eof_and_cancel_even_when_silent() {
        let live = job(
            r#"echo '{"vertexes":[{"digest":"a"}],"logs":[{"vertex":"a","data":"YQ=="}]}' >&2
            exec sleep 5"#,
        );
        let received = Cell::new(false);
        let err = collect(
            live,
            &Build::default(),
            true,
            false,
            || received.get(),
            |snapshot| {
                assert_eq!(snapshot.steps.len(), 1);
                assert!(snapshot.steps[0].lines.is_empty());
                received.set(true);
            },
        )
        .unwrap_err();
        assert!(received.get());
        assert!(err.to_string().contains("cancelled"));
    }
}
