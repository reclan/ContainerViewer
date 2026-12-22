//! Per-record Buildx metadata, historical source and output descriptors.
use super::{
    Build,
    cli::{self, Fields, build_id},
};
use crate::process::{Chunk, Job};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::DateTime;
use flate2::read::GzDecoder;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

#[derive(Clone, Default)]
pub struct BuildMeta {
    pub repository: String,
    pub revision: String,
    pub context: String,
    pub dockerfile: String,
    pub target: String,
    pub status: String,
    pub started: String,
    pub completed: String,
    pub platforms: Vec<String>,
    pub duration_ns: Option<u64>,
    pub total_steps: usize,
    pub completed_steps: usize,
    pub cached_steps: usize,
}

#[derive(Clone, Default)]
pub struct Artifact {
    pub kind: String,
    pub digest: String,
    pub platform: String,
    pub size: Option<u64>,
}

#[derive(Clone, Default)]
pub struct BuildDetails {
    pub meta: BuildMeta,
    pub platform: String,
    pub args: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    pub named_contexts: Vec<(String, String)>,
    pub config: Vec<(String, String)>,
    pub dependencies: Vec<Artifact>,
    pub artifacts: Vec<Artifact>,
    /// Each name is paired with its own exporter's output digest.
    pub tags: Vec<(String, String)>,
    pub source: Option<String>,
    pub error: String,
    pub error_source: String,
    pub error_line: Option<usize>,
    pub warning: String,
}

fn inspect(reference: &str, cancelled: impl Fn() -> bool) -> Result<Value> {
    let id = build_id(reference)?;
    let output = cli::run_cancellable(
        &["buildx", "history", "inspect", "--format", "json", "--", id],
        30,
        cancelled,
    )?;
    let data: Value = serde_json::from_str(&output.stdout).context("Invalid Buildx record")?;
    let actual = data.s("Ref");
    ensure!(
        data.is_object() && (actual.is_empty() || actual == id || actual == reference),
        "Buildx returned an unexpected record."
    );
    Ok(data)
}

/// List and history requests must not export records or load separate attachments.
pub fn inspect_meta(reference: &str, cancelled: impl Fn() -> bool + Copy) -> Result<BuildMeta> {
    Ok(build_meta(&inspect(reference, cancelled)?))
}

#[derive(Default)]
pub struct Related {
    pub records: Vec<(Build, BuildMeta)>,
    // Full visible references that collide with a different older node.
    pub ambiguous: HashSet<String>,
}

/// Only the History tab requests older pages. A matching name narrows the
/// lookup cost, but the caller still compares repository, target and platforms.
pub fn related_candidates(
    build: &Build,
    visible: &[Build],
    cancelled: impl Fn() -> bool + Copy,
) -> Result<Related> {
    super::snapshot().run(|| {
        let (older, ambiguous) = older_candidates(build, visible, |before| {
            let filter = format!("startedAt<{before}");
            let out = cli::run_cancellable(
                &[
                    "buildx",
                    "history",
                    "ls",
                    "--format",
                    "json",
                    "--no-trunc",
                    "--filter",
                    &filter,
                ],
                30,
                cancelled,
            )?;
            out.stdout
                .lines()
                .filter(|s| !s.trim().is_empty())
                .map(|line| Ok(super::build_from_row(&serde_json::from_str(line)?)))
                .collect()
        })?;
        let mut records = Vec::new();
        for row in older {
            ensure!(!cancelled(), "Docker request cancelled");
            // A record can disappear between listing and inspection.
            if let Ok(meta) = inspect_meta(&row.ref_id, cancelled) {
                records.push((row, meta));
            }
        }
        ensure!(!cancelled(), "Docker request cancelled");
        Ok(Related { records, ambiguous })
    })
}

fn older_candidates(
    build: &Build,
    visible: &[Build],
    mut page: impl FnMut(&str) -> Result<Vec<Build>>,
) -> Result<(Vec<Build>, HashSet<String>)> {
    build_id(&build.ref_id)?;
    let Some((builder, _)) = build.ref_id.split_once('/') else {
        return Ok(Default::default());
    };
    let created = |b: &Build| DateTime::parse_from_rfc3339(&b.created).ok();
    let Some(mut before) = visible.iter().filter_map(created).min() else {
        return Ok(Default::default());
    };
    let mut older = Vec::new();
    for _ in 0..5 {
        // Older versions may reject or ignore filters. Never loop on a
        // repeated page or lose the runs already in the main inventory.
        let Ok(mut rows) = page(&before.to_rfc3339()) else {
            break;
        };
        rows.retain(|b| created(b).is_some_and(|t| t < before));
        let Some(next) = rows.iter().filter_map(created).min() else {
            break;
        };
        before = next;
        older.extend(rows);
    }
    // Buildx inspect accepts only the final ID. Check against *all* pages,
    // including unrelated targets and the visible inventory, before inspecting.
    let mut refs = HashSet::new();
    let mut ids = HashSet::new();
    let mut ambiguous = HashSet::new();
    for b in visible.iter().chain(&older) {
        if let Ok(key) = build_id(&b.ref_id)
            && refs.insert(&b.ref_id)
            && !ids.insert(key)
        {
            ambiguous.insert(key);
        }
    }
    let conflicts = visible
        .iter()
        .filter(|b| build_id(&b.ref_id).is_ok_and(|id| ambiguous.contains(id)))
        .map(|b| b.ref_id.clone())
        .collect();
    let mut seen: HashSet<_> = visible.iter().map(|b| &b.ref_id).collect();
    Ok((
        older
            .iter()
            .filter(|b| {
                b.name == build.name
                    && !b.name.is_empty()
                    && b.ref_id
                        .split_once('/')
                        .is_some_and(|(name, node)| name == builder && node.contains('/'))
                    && build_id(&b.ref_id).is_ok_and(|key| !ambiguous.contains(key))
                    && seen.insert(&b.ref_id)
            })
            .take(30)
            .cloned()
            .collect(),
        conflicts,
    ))
}

// Keep the repository path useful for grouping builds. Strip user info from
// both URL and scp-style Git remotes, and omit queries, fragments and ambiguous
// encoded delimiters. A package URL uses @ for its version, not authority.
fn location(raw: &str) -> String {
    let path = raw.trim().split(['?', '#']).next().unwrap_or_default();
    if path.starts_with("pkg:") && !path.contains("://") {
        return path.to_owned();
    }
    let (scheme, rest) = path.split_at(path.find("://").map_or(0, |i| i + 3));
    let (authority, suffix) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or_default();
    if cli::sensitive_uri(host)
        || host.is_empty() && authority.contains('@')
        || !scheme.is_empty() && cli::sensitive_uri(suffix)
    {
        return String::new();
    }
    format!("{scheme}{host}{suffix}")
}

fn platform_name(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "unknown/unknown" | "unknown" => String::new(),
        name => name.to_owned(),
    }
}

pub fn build_meta(data: &Value) -> BuildMeta {
    let mut platforms: Vec<_> = data
        .list("Platform")
        .iter()
        .filter_map(Value::as_str)
        .chain([data.s("Platform")])
        .flat_map(|s| s.split(','))
        .map(platform_name)
        .filter(|s| !s.is_empty())
        .collect();
    // Buildx omits Platform if no explicit --platform was given. Manifests
    // still identify the target, which can differ from the client's host.
    if platforms.is_empty() {
        platforms.extend(
            data.list("Attachments")
                .iter()
                .map(|a| platform_name(a.s("Platform")))
                .filter(|s| !s.is_empty()),
        );
    }
    platforms.sort_unstable();
    platforms.dedup();
    let started = cli::iso(data.s("StartedAt"));
    let completed = cli::iso(data.s("CompletedAt"));
    let duration_ns = data["Duration"].as_u64().or_else(|| {
        let end = DateTime::parse_from_rfc3339(&completed).ok()?;
        let start = DateTime::parse_from_rfc3339(&started).ok()?;
        (end - start).num_nanoseconds()?.try_into().ok()
    });
    BuildMeta {
        repository: location(data.s("VCSRepository")),
        revision: data.text("VCSRevision"),
        context: location(data.s("Context")),
        dockerfile: data.text("Dockerfile"),
        target: data.text("Target"),
        status: data.text("Status"),
        started,
        completed,
        platforms,
        duration_ns,
        total_steps: data.count("NumTotalSteps"),
        completed_steps: data.count("NumCompletedSteps"),
        cached_steps: data.count("NumCachedSteps"),
    }
}

fn pairs(data: &Value, field: &str) -> Vec<(String, String)> {
    data.list(field)
        .iter()
        .map(|item| {
            let value = item.s("Value");
            let display = match field {
                "NamedContexts" => location(value),
                "BuildArgs" if !value.contains("://") => value.to_owned(),
                _ => cli::diagnostic(value),
            };
            (item.text("Name"), display)
        })
        .collect()
}

fn configuration(data: &Value) -> Vec<(String, String)> {
    let mut config = Vec::new();
    for (name, value) in data["Config"].as_object().into_iter().flatten() {
        let display = match value {
            Value::String(s) => cli::diagnostic(s),
            Value::Bool(_) | Value::Number(_) => value.to_string(),
            Value::Array(items) if items.iter().all(Value::is_string) => cli::diagnostic(
                &items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            _ => continue, // RestRaw contains arbitrary frontend parameters.
        };
        config.push((name.clone(), display));
    }
    if let Some(keep) = data["KeepGitDir"].as_bool() {
        config.push(("KeepGitDir".into(), keep.to_string()));
    }
    config
}

fn decode(data: &str) -> Option<String> {
    let text = String::from_utf8(STANDARD.decode(data).ok()?).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn details(data: &Value, requested: &str) -> BuildDetails {
    let meta = build_meta(data);
    let platform = meta
        .platforms
        .iter()
        .find(|p| p.as_str() == requested)
        .or_else(|| meta.platforms.first())
        .cloned()
        .unwrap_or_default();
    // Error.Sources is Go []byte (Base64 JSON) containing a preformatted
    // excerpt. Do not misrepresent a few numbered lines as a complete file.
    let error = cli::diagnostic(data["Error"].s("Message"));
    let excerpt = data["Error"].s("Sources");
    let error_source = cli::diagnostic(&decode(excerpt).unwrap_or_else(|| excerpt.to_owned()));
    static LINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^\s*(\d+)\s*\|\s*>>>|\bon line (\d+)\b|:(\d+)\s*$").unwrap()
    });
    let error_line = [&error_source, &error]
        .into_iter()
        .find_map(|s| {
            LINE.captures(s)?
                .iter()
                .flatten()
                .nth(1)?
                .as_str()
                .parse()
                .ok()
        })
        .filter(|&n| n > 0);
    let artifacts = data
        .list("Attachments")
        .iter()
        .map(|a| Artifact {
            kind: a.text("Type"),
            digest: a.text("Digest"),
            platform: platform_name(a.s("Platform")),
            size: a["Size"].as_u64(),
        })
        .collect();
    // Inspect's Materials come from the *first* provenance. On a
    // multi-platform build only use dependencies from the chosen attachment.
    let dependencies = if meta.platforms.len() <= 1 {
        materials(data.list("Materials"), &platform)
    } else {
        Vec::new()
    };
    BuildDetails {
        meta,
        platform,
        args: pairs(data, "BuildArgs"),
        labels: pairs(data, "Labels"),
        named_contexts: pairs(data, "NamedContexts"),
        config: configuration(data),
        dependencies,
        artifacts,
        error,
        error_source,
        error_line,
        ..Default::default()
    }
}

fn materials(items: &[Value], platform: &str) -> Vec<Artifact> {
    let mut dependencies = Vec::new();
    for item in items {
        let uri = item["uri"].as_str().unwrap_or_else(|| item.s("URI"));
        let kind = location(uri);
        // BuildKit package URLs usually encode the dependency platform,
        // which can differ from the target (e.g. FROM --platform=$BUILDPLATFORM).
        let arch = uri
            .split_once('?')
            .and_then(|(_, query)| {
                query
                    .split(['&', '#'])
                    .find_map(|pair| pair.strip_prefix("platform="))
            })
            .or_else(|| item["platform"].as_str())
            .or_else(|| item["Platform"].as_str())
            .unwrap_or(platform);
        let arch = platform_name(arch).replace("%2f", "/");
        let mut digests: Vec<_> = item
            .list("Digests")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if let Some(map) = item["digest"].as_object() {
            digests.extend(
                map.iter()
                    .filter_map(|(algo, v)| Some(format!("{algo}:{}", v.as_str()?))),
            );
        }
        if digests.is_empty() {
            digests.push(String::new());
        }
        for digest in digests {
            dependencies.push(Artifact {
                kind: kind.clone(),
                digest,
                platform: arch.clone(),
                size: None,
            });
        }
    }
    dependencies
}

fn dockerfile(predicate: &Value, filename: &str) -> Option<String> {
    let metadata = &predicate["runDetails"]["metadata"]["buildkit_metadata"];
    let legacy = &predicate["metadata"]["https://mobyproject.org/buildkit@v1#metadata"];
    let filename = filename.trim_start_matches("./");
    let filename = if filename.is_empty() {
        "Dockerfile"
    } else {
        filename
    };
    for source in [metadata, legacy] {
        let infos = source["source"].list("infos");
        let name = |info: &&Value| info.s("filename").trim_start_matches("./") == filename;
        let exact = infos.iter().find(name);
        // Buildx can report a path relative to the context while the frontend
        // recorded a basename. Never guess among multiple same-named sources.
        let candidate = exact.or_else(|| {
            let mut matches = infos.iter().filter(|info| {
                let path = info.s("filename").trim_start_matches("./");
                path.rsplit('/').next() == Some(filename)
                    || filename.rsplit('/').next() == Some(path)
            });
            let first = matches.next()?;
            matches.next().is_none().then_some(first)
        });
        if let Some(info) = candidate
            && let Some(data) = info["data"].as_str().and_then(decode)
        {
            return Some(data);
        }
    }
    None
}

fn load_provenance(details: &mut BuildDetails, value: &Value) {
    let predicate = value.get("predicate").unwrap_or(value);
    details.source = dockerfile(predicate, &details.meta.dockerfile);
    if let Some(deps) = predicate["buildDefinition"]["resolvedDependencies"]
        .as_array()
        .or_else(|| predicate["materials"].as_array())
    {
        details.dependencies = materials(deps, &details.platform);
    }
}

fn provenance(details: &BuildDetails) -> Option<&Artifact> {
    details
        .artifacts
        .iter()
        .filter(|a| a.kind.starts_with("https://slsa.dev/provenance/"))
        .filter(|a| {
            a.platform == details.platform
                || a.platform.is_empty() && details.meta.platforms.len() <= 1
        })
        .max_by_key(|a| (!a.platform.is_empty(), a.kind.ends_with("/v1")))
}

fn attachment(id: &str, digest: &str, cancelled: impl Fn() -> bool) -> Result<Value> {
    let output = cli::run_cancellable(
        &[
            "buildx",
            "history",
            "inspect",
            "attachment",
            "--",
            id,
            digest,
        ],
        30,
        cancelled,
    )?;
    Ok(serde_json::from_str(&output.stdout)?)
}

/// Inspect once; only the selected record needs the heavier archive/attestation
/// calls. An older builder may supply just the basic inspection data.
pub fn build_details(
    reference: &str,
    platform: &str,
    cancelled: impl Fn() -> bool + Copy,
) -> Result<BuildDetails> {
    let id = build_id(reference)?;
    super::snapshot().run(|| {
        let data = inspect(reference, cancelled)?;
        let mut result = details(&data, platform);
        if result.meta.status.eq_ignore_ascii_case("running") {
            return Ok(result);
        }
        let bundle = export(id, cancelled)
            .and_then(|data| inspect_archive(&data, id, &mut result, cancelled));
        if bundle.is_err() {
            result.warning =
                "Buildx export unavailable. Tags, descriptor sizes and trace may be missing."
                    .into();
        }
        // A builder may retain an attachment outside the bundle, or not
        // support exporting history at all. Fetch only this platform's digest.
        if !matches!(bundle, Ok(true))
            && let Some(a) = provenance(&result)
            && !a.digest.is_empty()
            && let Ok(value) = attachment(id, &a.digest, cancelled)
        {
            load_provenance(&mut result, &value);
        }
        ensure!(!cancelled(), "Docker request cancelled");
        Ok(result)
    })
}

const ARCHIVE_LIMIT: usize = 32 * 1024 * 1024;
const EXPANDED_LIMIT: usize = 64 * 1024 * 1024;
const ENTRY_LIMIT: usize = 1024;
const HISTORY_MEDIA_TYPE: &str = "application/vnd.buildkit.historyrecord.v0";

fn export(id: &str, cancelled: impl Fn() -> bool + Copy) -> Result<Vec<u8>> {
    ensure!(!cancelled(), "Docker request cancelled");
    let mut job = Job::spawn(
        super::command()?
            .args(["buildx", "history", "export", "--", id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        Duration::from_secs(30),
    )?;
    let mut bytes = Vec::new();
    let mut buf = [0; 16384];
    while let Some(chunk) = job.read(&mut buf, cancelled)? {
        // Stderr contains exporter progress. Drain it, never combine it with binary stdout.
        if let Chunk::Stdout(data) = chunk {
            ensure!(
                bytes.len() + data.len() <= ARCHIVE_LIMIT,
                "Build export exceeds 32 MiB"
            );
            bytes.extend_from_slice(data);
        }
    }
    ensure!(job.wait(cancelled)?.success(), "Build export failed");
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut decoder = GzDecoder::new(bytes.as_slice());
        let mut expanded = Vec::new();
        loop {
            ensure!(!cancelled(), "Docker request cancelled");
            let n = decoder.read(&mut buf)?;
            if n == 0 {
                return Ok(expanded);
            }
            ensure!(
                expanded.len() + n <= EXPANDED_LIMIT,
                "Expanded build export exceeds 64 MiB"
            );
            expanded.extend_from_slice(&buf[..n]);
        }
    }
    Ok(bytes)
}

type Files<'a> = HashMap<String, &'a [u8]>;

// Index byte ranges in the in-memory tar. Never extract, follow links, or
// interpret extended/sparse entries. Count even skipped entries toward the cap.
fn archive_files(data: &[u8], cancelled: impl Fn() -> bool) -> Result<Files<'_>> {
    let mut archive = tar::Archive::new(data);
    let mut files = HashMap::new();
    for (i, entry) in archive.entries()?.raw(true).enumerate() {
        ensure!(!cancelled(), "Docker request cancelled");
        ensure!(i < ENTRY_LIMIT, "Too many build export entries");
        let entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path_bytes();
        let name = std::str::from_utf8(&path)?;
        if name == "index.json" || name.starts_with("blobs/") {
            let start = usize::try_from(entry.raw_file_position())?;
            let end = start
                .checked_add(usize::try_from(entry.size())?)
                .context("Invalid entry size")?;
            let content = data.get(start..end).context("Truncated build export")?;
            ensure!(
                files.insert(name.to_owned(), content).is_none(),
                "Duplicate build export entry"
            );
        }
    }
    Ok(files)
}

fn blob(files: &Files, digest: &str) -> Result<Value> {
    let (algorithm, hash) = digest
        .split_once(':')
        .context("Invalid descriptor digest")?;
    let path = format!("blobs/{algorithm}/{hash}");
    let data = files.get(&path).context("Missing build export blob")?;
    Ok(serde_json::from_slice(data)?)
}

fn inspect_archive(
    data: &[u8],
    id: &str,
    details: &mut BuildDetails,
    cancelled: impl Fn() -> bool,
) -> Result<bool> {
    let files = archive_files(data, cancelled)?;
    let index: Value =
        serde_json::from_slice(files.get("index.json").context("Missing build index")?)?;
    ensure!(
        index.list("manifests").len() == 1,
        "Expected one build history manifest"
    );
    let manifest = blob(&files, index["manifests"][0].s("digest"))?;
    let config = &manifest["config"];
    ensure!(
        config.s("mediaType") == HISTORY_MEDIA_TYPE,
        "Unknown Buildx history format"
    );
    let record = blob(&files, config.s("digest"))?;
    ensure!(record.s("Ref") == id, "Mismatched Buildx history record");
    load_outputs(details, &record, &files);
    if let Some(a) = provenance(details)
        && let Ok(value) = blob(&files, &a.digest)
    {
        load_provenance(details, &value);
        return Ok(true);
    }
    Ok(false)
}

fn descriptor(details: &mut BuildDetails, value: &Value, platform: &str, fallback: &str) {
    let digest = value.s("digest");
    if digest.is_empty() {
        return;
    }
    let size = value["size"].as_u64();
    if let Some(known) = details
        .artifacts
        .iter_mut()
        .find(|a| a.digest == digest && (a.platform == platform || a.platform.is_empty()))
    {
        known.size = size.or(known.size);
        if known.platform.is_empty() {
            known.platform = platform.to_owned();
        }
        return;
    }
    let kind = value["annotations"]["in-toto.io/predicate-type"]
        .as_str()
        .or_else(|| value["media_type"].as_str())
        .unwrap_or(fallback);
    details.artifacts.push(Artifact {
        kind: kind.to_owned(),
        digest: digest.to_owned(),
        platform: platform.to_owned(),
        size,
    });
}

fn load_outputs(details: &mut BuildDetails, record: &Value, files: &Files) {
    let platforms = record["Results"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(p, v)| (platform_name(p), v));
    for (platform, result) in std::iter::once((String::new(), &record["Result"])).chain(platforms) {
        for a in result.list("Attestations") {
            descriptor(details, a, &platform, "Attestation");
        }
        for (index, output) in result["Results"].as_object().into_iter().flatten() {
            let digest = output.s("digest");
            if digest.is_empty() {
                continue;
            }
            descriptor(details, output, &platform, "Result");
            // An OCI index's size describes the JSON document. Child manifest
            // descriptors carry their own sizes; none is the on-disk image size.
            if matches!(
                output.s("media_type"),
                "application/vnd.oci.image.index.v1+json"
                    | "application/vnd.docker.distribution.manifest.list.v2+json"
            ) && let Ok(index) = blob(files, digest)
            {
                for manifest in index.list("manifests") {
                    if let Some(item) = details
                        .artifacts
                        .iter_mut()
                        .find(|a| a.digest == manifest.s("digest"))
                    {
                        item.size = manifest["size"].as_u64().or(item.size);
                    }
                }
            }
            let Some(exporter) = index
                .parse::<usize>()
                .ok()
                .and_then(|i| record.list("Exporters").get(i))
            else {
                continue;
            };
            if exporter.s("Type") == "image" {
                details.tags.extend(
                    exporter["Attrs"]
                        .s("name")
                        .split(',')
                        .map(str::trim)
                        .filter(|name| !name.is_empty() && *name != "*")
                        .map(|name| (name.to_owned(), digest.to_owned())),
                );
            }
        }
    }
    details.tags.sort_unstable();
    details.tags.dedup();
    // Buildx rewrites traces while exporting. Label this descriptor accordingly.
    let trace = &record["trace"];
    if !trace.s("digest").is_empty() {
        details.artifacts.push(Artifact {
            kind: "Trace (exported)".into(),
            digest: trace.text("digest"),
            size: trace["size"].as_u64(),
            ..Default::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(id: &str, second: usize) -> Build {
        Build {
            ref_id: format!("builder/node/{id}"),
            created: format!("2026-01-01T00:00:{second:02}Z"),
            name: "app".to_owned(),
            ..Build::default()
        }
    }

    #[test]
    fn older_pages_skip_known_rows_and_ambiguous_short_ids_across_pages() {
        let visible = [run("selected", 10), run("known", 9)];
        let mut cursors = Vec::new();
        let (records, conflicts) = older_candidates(&visible[0], &visible, |before| {
            cursors.push(
                DateTime::parse_from_rfc3339(before)?
                    .format("%S")
                    .to_string(),
            );
            Ok(match cursors.len() {
                1 => vec![
                    run("known", 9),
                    Build {
                        ref_id: "builder/other/known".into(),
                        ..run("", 7)
                    },
                    run("old", 8),
                    run("old", 8),
                    run("ambiguous", 7),
                ],
                2 => vec![
                    Build {
                        ref_id: "builder/other/ambiguous".into(),
                        name: "other".into(),
                        ..run("", 6)
                    },
                    Build {
                        ref_id: "other/node/id".into(),
                        ..run("", 5)
                    },
                    run("", 4),
                    run("older", 3),
                ],
                _ => vec![run("older", 3)], // Builder ignored --filter.
            })
        })
        .unwrap();
        assert!(conflicts.contains("builder/node/known"));
        assert_eq!(cursors, ["09", "07", "03"]);
        assert_eq!(
            records
                .iter()
                .map(|r| r.ref_id.as_str())
                .collect::<Vec<_>>(),
            ["builder/node/old", "builder/node/older"]
        );
    }

    #[test]
    fn older_history_lookup_is_bounded_and_optional() {
        let visible = [run("selected", 59)];
        let mut pages = 0;
        let (records, _) = older_candidates(&visible[0], &visible, |_| {
            pages += 1;
            Ok((0..10)
                .map(|i| run(&format!("{pages}-{i}"), 59 - pages))
                .collect())
        })
        .unwrap();
        assert!(pages <= 5);
        assert_eq!(records.len(), 30);
        assert!(
            older_candidates(&visible[0], &visible, |_| anyhow::bail!("unsupported"))
                .unwrap()
                .0
                .is_empty()
        );
        assert!(related_candidates(&visible[0], &visible, || true).is_err());
    }

    #[test]
    fn metadata_uses_record_platforms_and_sanitizes_remotes() {
        let mut data = json!({
            "VCSRepository":"https://me:secret@example.org/path/repo.git?token=private#branch",
            "Context":"git@example.org:path/repo.git#ref",
            "StartedAt":"2026-01-01T00:00:01Z",
            "CompletedAt":"2026-01-01T00:00:01.005Z",
            "Platform":["linux/arm64","linux/amd64","Linux/ARM64"],
            "Attachments":[{"Platform":"linux/arm/v7"},{"Platform":"unknown/unknown"}],
        });
        let meta = build_meta(&data);
        assert_eq!(meta.repository, "https://example.org/path/repo.git");
        assert_eq!(meta.context, "example.org:path/repo.git");
        assert_eq!(meta.platforms, ["linux/amd64", "linux/arm64"]);
        assert_eq!(meta.duration_ns, Some(5_000_000));
        data["Platform"] = Value::Null;
        assert_eq!(build_meta(&data).platforms, ["linux/arm/v7"]);
        assert_eq!(location("https://me:secret%40host/repo"), "");
    }

    #[test]
    fn error_excerpt_is_not_a_complete_dockerfile() {
        let data = json!({
            "Error":{"Message":"failed to solve", "Sources":STANDARD.encode("Dockerfile:12\n 12 | >>> RUN false\n")},
            "BuildArgs":[{"Name":"KEY","Value":"secret"}],
            "Config":{"Network":"host","RestRaw":[{"Name":"build-arg:KEY","Value":"secret"}]},
            "NamedContexts":[{"Name":"repo","Value":"https://user:token@host/repo"}],
        });
        let d = details(&data, "");
        assert_eq!(d.error, "failed to solve");
        assert_eq!(d.error_line, Some(12));
        assert!(d.error_source.contains(">>> RUN false"));
        assert!(d.source.is_none());
        assert_eq!(d.config, [("Network".into(), "host".into())]);
        assert_eq!(d.args, [("KEY".into(), "secret".into())]);
        assert_eq!(d.named_contexts[0].1, "https://host/repo");
    }

    #[test]
    fn matches_provenance_by_platform_and_filename() {
        let data = json!({
            "Dockerfile":"prod/Dockerfile",
            "Materials":[{"URI":"first-platform-only"}],
            "Attachments":[
                {"Type":"https://slsa.dev/provenance/v1", "Digest":"sha256:1","Platform":"linux/amd64"},
                {"Type":"https://slsa.dev/provenance/v1", "Digest":"sha256:2","Platform":"linux/arm64"},
            ]
        });
        let mut d = details(&data, "linux/arm64");
        assert!(d.dependencies.is_empty());
        assert_eq!(provenance(&d).unwrap().digest, "sha256:2");
        let predicate = json!({
            "buildDefinition":{"resolvedDependencies":[
                {"uri":"pkg:docker/base@latest?platform=linux%2Famd64","digest":{"sha256":"abc"}}
            ]},
            "runDetails":{"metadata":{"buildkit_metadata":{"source":{"infos":[
                {"filename":"dev/Dockerfile","data":STANDARD.encode("FROM dev")},
                {"filename":"prod/Dockerfile","data":STANDARD.encode("FROM prod\n")},
            ]}}}}
        });
        assert!(dockerfile(&predicate, "Dockerfile").is_none());
        load_provenance(&mut d, &json!({"predicate":predicate}));
        assert_eq!(d.source.as_deref(), Some("FROM prod\n"));
        assert_eq!(d.dependencies[0].kind, "pkg:docker/base@latest");
        assert_eq!(d.dependencies[0].digest, "sha256:abc");
        assert_eq!(d.dependencies[0].platform, "linux/amd64");
    }

    #[test]
    fn legacy_attestation_and_missing_source() {
        let mut d = BuildDetails::default();
        let predicate = json!({
            "metadata":{"https://mobyproject.org/buildkit@v1#metadata":{
                "source":{"infos":[{"filename":"Dockerfile","data":STANDARD.encode("FROM legacy")}]}
            }},
            "materials":[{"uri":"git+https://user:token@host/project","digest":{"sha256":"def"}}]
        });
        load_provenance(&mut d, &predicate);
        assert_eq!(d.source.as_deref(), Some("FROM legacy"));
        assert_eq!(d.dependencies[0].kind, "git+https://host/project");
        d.meta.dockerfile = "other.txt".into();
        load_provenance(&mut d, &predicate);
        assert!(d.source.is_none());
    }

    fn tar(entries: &[(&str, Value)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, value) in entries {
            let content = value.to_string();
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, name, content.as_bytes())
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn archive_links_tags_to_image_exporter_results_and_merges_sizes() {
        let record = json!({
            "Ref":"abc",
            "Exporters":[
                {"Type":"image","Attrs":{"name":"absent"}},
                {"Type":"image","Attrs":{"name":" *, image:tag, image:other, "}},
                {"Type":"local","Attrs":{"name":"local-only"}}
            ],
            "Result":{"Results":{"1":{
                "digest":"sha256:index","size":856,"media_type":"application/vnd.oci.image.index.v1+json"
            }}},
            "Results":{"linux/amd64":{
                "Attestations":[{"digest":"sha256:prov","size":128,
                    "annotations":{"in-toto.io/predicate-type":"https://slsa.dev/provenance/v1"}}],
                "Results":{"2":{"digest":"sha256:other"}}
            }},
            "trace":{"digest":"sha256:trace","size":64}
        });
        let tar = tar(&[
            ("blobs/sha256/config", record),
            (
                "blobs/sha256/index",
                json!({"manifests":[{"digest":"sha256:child","size":1431}]}),
            ),
            (
                "blobs/sha256/prov",
                json!({"buildDefinition":{"resolvedDependencies":[{"uri":"base"}]}}),
            ),
            (
                "blobs/sha256/manifest",
                json!({"config":{"mediaType":HISTORY_MEDIA_TYPE,"digest":"sha256:config"}}),
            ),
            (
                "index.json",
                json!({"manifests":[{"digest":"sha256:manifest"}]}),
            ),
        ]);
        let mut result = details(
            &json!({"Attachments":[
                {"Digest":"sha256:index","Type":"index"},
                {"Digest":"sha256:child","Type":"manifest","Platform":"linux/amd64"}
            ]}),
            "",
        );
        assert!(inspect_archive(&tar, "wrong", &mut result, || false).is_err());
        assert!(inspect_archive(&tar, "abc", &mut result, || false).unwrap());
        assert_eq!(
            result.tags,
            [
                ("image:other".into(), "sha256:index".into()),
                ("image:tag".into(), "sha256:index".into()),
            ]
        );
        assert_eq!(result.dependencies[0].kind, "base");
        assert_eq!(result.artifacts.len(), 5);
        assert_eq!(result.artifacts[0].size, Some(856));
        assert_eq!(result.artifacts[1].size, Some(1431));
        assert_eq!(result.artifacts[2].platform, "linux/amd64");
        assert_eq!(result.artifacts[3].size, None);
        assert_eq!(result.artifacts[4].kind, "Trace (exported)");
    }

    #[test]
    fn enforces_limits_and_cancellation_without_starting_docker() {
        let oversized = tar(&vec![("ignored", Value::Null); ENTRY_LIMIT + 1]);
        assert!(archive_files(&oversized, || false).is_err());
        let duplicate = tar(&[("index.json", json!({})), ("index.json", json!({}))]);
        assert!(archive_files(&duplicate, || false).is_err());
        assert!(archive_files(&duplicate[..513], || false).is_err());
        assert!(archive_files(&duplicate, || true).is_err());
        assert!(build_details("node/--flag", "", || false).is_err());
        assert!(build_details("builder/node/id", "", || true).is_err());
    }
}
