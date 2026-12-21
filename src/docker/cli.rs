//! Docker is always invoked directly, preserving the configured CLI context and credentials.
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, SecondsFormat};
use regex::Regex;
use serde_json::Value;
use std::{
    io::{self, Read},
    process::{Command, Stdio},
    sync::{LazyLock, mpsc},
    thread,
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

const OUTPUT_LIMIT: u64 = 32 * 1024 * 1024;
pub(super) const JSON: &str = "{{json .}}";

pub(super) struct Output {
    pub stdout: String,
    pub stderr: String,
}

pub(super) fn sensitive_uri(uri: &str) -> bool {
    // User info, query strings and fragments may contain credentials. Treat
    // encoded separators conservatively instead of decoding untrusted input.
    static PRIVATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)[@?#]|%(?:40|3f|23|25)").unwrap());
    PRIVATE.is_match(uri)
}

fn diagnostic(stderr: &str) -> String {
    static URI: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"<>]+"#).unwrap());
    let plain = strip_ansi(stderr.trim());
    // Identify the complete URI before applying the display limit. The '@'
    // separating credentials from the host may be beyond that limit.
    URI.replace_all(&plain, |parts: &regex::Captures<'_>| {
        if sensitive_uri(&parts[0]) {
            "[redacted URI]".to_owned()
        } else {
            parts[0].to_owned()
        }
    })
    .chars()
    .take(4096)
    .collect()
}

// Drain both pipes while the CLI is running. A full stderr pipe can otherwise
// block a command that is still producing stdout, especially docker logs.
fn drain(pipe: impl Read + Send + 'static) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let read = pipe.take(OUTPUT_LIMIT + 1).read_to_end(&mut buf);
        let _ = tx.send(read.map(|_| buf));
    });
    rx
}

fn execute(
    mut command: Command,
    args: &[&str],
    seconds: u64,
    allow_vanished: bool,
    stdin: Stdio,
) -> Result<Output> {
    let timeout = Duration::from_secs(seconds);
    let start = Instant::now();
    let mut child = command
        .args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Cannot start Docker CLI. Check that docker is in PATH")?;
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let status = match child.wait_timeout(timeout) {
        Ok(Some(status)) => status,
        result => {
            let _ = child.kill();
            let _ = child.wait();
            result.context("Cannot wait for Docker CLI")?;
            bail!("Docker timed out. Refresh the current state before retrying.");
        }
    };
    let receive = |pipe: mpsc::Receiver<io::Result<Vec<u8>>>| -> Result<String> {
        let data = pipe
            .recv_timeout(timeout.saturating_sub(start.elapsed()))
            .context("Timed out reading Docker output")??;
        ensure!(
            data.len() as u64 <= OUTPUT_LIMIT,
            "Docker returned too much output. Try a smaller result set."
        );
        Ok(String::from_utf8_lossy(&data).into_owned())
    };
    let stdout = receive(stdout)?;
    let stderr = receive(stderr)?;
    // A resource can disappear between listing IDs and inspecting them.
    let vanished = allow_vanished
        && stdout.trim_start().starts_with('[')
        && (stderr.contains("No such container") || stderr.contains("No such volume"));
    if !status.success() && !vanished {
        // Command arguments may include credentials. Report only the CLI diagnostic.
        let diagnostic = diagnostic(&stderr);
        ensure!(!diagnostic.is_empty(), "Docker command failed ({status}).");
        bail!("{diagnostic}");
    }
    Ok(Output { stdout, stderr })
}

// This one discovery call must be unbound. It never reaches the daemon.
pub(super) fn active_context() -> Result<String> {
    Ok(execute(
        Command::new("docker"),
        &["context", "show"],
        10,
        false,
        Stdio::null(),
    )?
    .stdout)
}

pub(super) fn run(args: &[&str], seconds: u64) -> Result<Output> {
    execute(super::command()?, args, seconds, false, Stdio::null())
}

pub(super) fn run_with_stdin(args: &[&str], seconds: u64, input: std::fs::File) -> Result<Output> {
    execute(super::command()?, args, seconds, false, input.into())
}

pub(super) fn inspect_many(kind: &str, ids: &[&str]) -> Result<Vec<Value>> {
    let mut objects = Vec::new();
    for batch in ids.chunks(100) {
        let mut args = vec![kind, "inspect", "--"];
        args.extend_from_slice(batch);
        let output = execute(super::command()?, &args, 30, true, Stdio::null())?;
        objects.extend(serde_json::from_str::<Vec<Value>>(&output.stdout)?);
    }
    Ok(objects)
}

pub(super) fn json(args: &[&str], timeout: u64) -> Result<Value> {
    serde_json::from_str(&run(args, timeout)?.stdout)
        .context("Unexpected Docker output. Check your Docker CLI version")
}

pub(super) fn rows(args: &[&str], timeout: u64) -> Result<Vec<Value>> {
    run(args, timeout)?
        .stdout
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(|line| serde_json::from_str(line).context("Unexpected Docker table format"))
        .collect()
}

// Docker uses JSON numbers for inspect, formatted strings for most list commands,
// and null instead of [] for some empty collections.
pub(super) trait Fields {
    fn s(&self, key: &str) -> &str;
    fn text(&self, key: &str) -> String;
    fn count(&self, key: &str) -> usize;
    fn list(&self, key: &str) -> &[Value];
}

impl Fields for Value {
    fn s(&self, key: &str) -> &str {
        self[key].as_str().unwrap_or_default()
    }
    fn text(&self, key: &str) -> String {
        self.s(key).to_owned()
    }
    fn count(&self, key: &str) -> usize {
        self[key]
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| self.s(key).parse().ok())
            .unwrap_or_default()
    }
    fn list(&self, key: &str) -> &[Value] {
        self[key].as_array().map(Vec::as_slice).unwrap_or_default()
    }
}

pub(super) fn strip_ansi(text: &str) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|(?:\x1b\[|\x{009b})[0-?]*[ -/]*[@-~]|\x1b[@-_]",
        )
        .unwrap()
    });
    ANSI.replace_all(text, "").into_owned()
}

// Disk usage uses decimal units; stats uses binary units for memory.
pub(super) fn bytes(text: &str) -> u64 {
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^([0-9]+(?:\.[0-9]+)?)\s*([kmgtpe]?)(i?)B").unwrap());
    let Some(captures) = SIZE.captures(text.trim()) else {
        return 0;
    };
    let amount: f64 = captures[1].parse().unwrap_or_default();
    let base: f64 = if captures[3].is_empty() {
        1000.0
    } else {
        1024.0
    };
    let power = " KMGTPE"
        .find(&captures[2].to_ascii_uppercase())
        .unwrap_or_default();
    (amount * base.powi(power as i32)).round() as u64
}

pub(super) fn iso(text: &str) -> String {
    if text.is_empty() || text.starts_with("0001-01-01") {
        return String::new();
    }
    // Docker tables sometimes use Go's timestamp with an offset and zone abbreviation.
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f %z %Z"))
        .map(|t| t.to_utc().to_rfc3339_opts(SecondsFormat::AutoSi, true))
        .unwrap_or_default()
}

pub(super) fn identifier<'a>(value: &'a str, kind: &str) -> Result<&'a str> {
    ensure!(
        value.len() <= 255
            && value.starts_with(|c: char| c.is_ascii_alphanumeric())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)),
        "Invalid {kind} name or ID."
    );
    Ok(value)
}

pub(super) fn image_ref(value: &str) -> Result<&str> {
    ensure!(
        value.len() <= 1024
            && value.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_./:@[]-".contains(c)),
        "Invalid image reference."
    );
    Ok(value)
}

// Buildx history ls returns builder/node/ref. Its other commands take the final component.
pub(super) fn build_id(value: &str) -> Result<&str> {
    let mut parts = value.rsplit('/');
    let id = identifier(parts.next().unwrap_or_default(), "build")?;
    ensure!(parts.clone().count() <= 2, "Invalid build reference.");
    for part in parts {
        identifier(part, "builder")?;
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_redacts_complete_uris_before_truncating() {
        let password = "x".repeat(5000);
        let error = format!(
            "Cannot connect to \x1b[31mssh://alice:{password}@example\x1b[0m or https://host/api?token=secret"
        );
        assert_eq!(
            diagnostic(&error),
            "Cannot connect to [redacted URI] or [redacted URI]"
        );
        assert_eq!(
            diagnostic("TCP://alice%40example#private"),
            "[redacted URI]"
        );
        assert_eq!(
            diagnostic("failed: ssh://alice%40example"),
            "failed: [redacted URI]"
        );
        assert_eq!(
            diagnostic("cannot open unix:///run/docker.sock"),
            "cannot open unix:///run/docker.sock"
        );
        assert_eq!(diagnostic(&password).len(), 4096);
    }
}
