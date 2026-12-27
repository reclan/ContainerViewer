//! Synchronous Docker Engine operations. Invoke from a worker, never the UI thread.
mod actions;
pub mod build_details;
pub mod build_steps;
mod cli;
mod context;
mod disk;
mod files;
mod model;
mod provider;
#[cfg(test)]
mod tests;

pub use actions::*;
pub use context::{
    ContextList, DIRECT_HOST_LABEL, ReadSlot, ReadTicket, Snapshot, command, context_name,
    contexts, discover_contexts, local_endpoint, snapshot, switch_context, terminal_command,
};
pub use disk::{
    disk, disk_reclaimable, volume_inventory, volume_inventory_with_preview, volume_usage, volumes,
};
pub use files::{files, read_file};
pub use model::*;

use anyhow::{Result, bail, ensure};
use cli::{
    Fields, JSON, build_id, bytes, identifier, image_ref, inspect_many, iso, json, rows, strip_ansi,
};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

pub fn info() -> Result<Info> {
    snapshot().run(read_info)
}

fn read_info() -> Result<Info> {
    let data = json(&["info", "--format", JSON], 30)?;
    let (context, endpoint) = context::description(data["ClientInfo"].s("Context"))?;
    let volume_count = ["Volumes", "VolumeCount"]
        .iter()
        .find_map(|key| {
            data[*key]
                .as_u64()
                .and_then(|count| count.try_into().ok())
                .or_else(|| data.s(key).parse().ok())
        })
        .or_else(disk::volume_count);
    Ok(Info {
        version: data.text("ServerVersion"),
        context,
        endpoint,
        storage_root: data.text("DockerRootDir"),
        driver: data.text("Driver"),
        cgroup_version: data.text("CgroupVersion"),
        name: data.text("Name"),
        os: data.text("OperatingSystem"),
        os_type: data.text("OSType"),
        arch: data.text("Architecture"),
        cpus: data.count("NCPU"),
        memory: data["MemTotal"].as_u64().unwrap_or_default(),
        running: data.count("ContainersRunning"),
        paused: data.count("ContainersPaused"),
        stopped: data.count("ContainersStopped"),
        images: data.count("Images"),
        volume_count,
    })
}

pub fn inspect(kind: &str, id: &str) -> Result<Value> {
    let id = match kind {
        "image" => image_ref(id)?,
        "container" | "volume" => identifier(id, kind)?,
        "build" => {
            return cli::read_json(
                &[
                    "buildx",
                    "history",
                    "inspect",
                    "--format",
                    "json",
                    "--",
                    build_id(id)?,
                ],
                30,
            );
        }
        _ => bail!("Unknown resource type."),
    };
    let mut result = cli::read_json(&[kind, "inspect", "--", id], 30)?;
    ensure!(result[0].is_object(), "Docker did not return a {kind}.");
    Ok(result[0].take())
}

fn container_ports(container: &Value) -> Vec<Port> {
    let current = container["NetworkSettings"]["Ports"].as_object();
    let exposed = container["Config"]["ExposedPorts"].as_object();
    // Only use configured host ports for stopped containers. A running
    // container's requested binding might not be published by the engine.
    let configured = container["HostConfig"]["PortBindings"]
        .as_object()
        .filter(|_| {
            !matches!(
                container["State"].s("Status"),
                "running" | "paused" | "restarting"
            )
        });
    let keys: std::collections::BTreeSet<_> = [current, configured, exposed]
        .into_iter()
        .flatten()
        .flat_map(|map| map.keys())
        .collect();
    let mut ports = Vec::new();
    for key in keys {
        let Some((target, protocol)) = key.split_once('/') else {
            continue;
        };
        let Ok(private) = target.parse::<u16>() else {
            continue;
        };
        if private == 0 || !matches!(protocol, "tcp" | "udp" | "sctp") {
            continue;
        }
        let bindings = [current, configured]
            .into_iter()
            .flatten()
            .filter_map(|map| map.get(key)?.as_array())
            .find(|values| !values.is_empty());
        let start = ports.len();
        for port in bindings.into_iter().flatten() {
            let Ok(public) = port.s("HostPort").parse() else {
                continue;
            };
            if public == 0 {
                continue;
            }
            let host = port.s("HostIp");
            let Ok(ip) =
                (if host.is_empty() { "0.0.0.0" } else { host }).parse::<std::net::IpAddr>()
            else {
                continue;
            };
            ports.push(Port {
                host: ip.to_string(),
                private,
                public,
                protocol: protocol.to_owned(),
            });
        }
        if ports.len() == start {
            ports.push(Port {
                private,
                protocol: protocol.to_owned(),
                ..Default::default()
            });
        }
    }
    // Put the click target first, before UDP or exposed-only ports.
    ports.sort_by_key(|p| (p.public == 0, p.protocol != "tcp", p.private));
    ports
}

fn container(c: &Value, status: &str) -> Container {
    let config = &c["Config"];
    Container {
        id: c.text("Id"),
        name: c.s("Name").trim_start_matches('/').to_owned(),
        image: config.text("Image"),
        image_id: c.text("Image"),
        state: c["State"].text("Status"),
        exit_code: c["State"]["ExitCode"].as_i64(),
        status: status.to_owned(),
        health: c["State"]["Health"].text("Status"),
        log_driver: c["HostConfig"]["LogConfig"].text("Type"),
        created: iso(c.s("Created")),
        started: iso(c["State"].s("StartedAt")),
        project: config["Labels"].text("com.docker.compose.project"),
        service: config["Labels"].text("com.docker.compose.service"),
        ports: container_ports(c),
        mounts: c
            .list("Mounts")
            .iter()
            .map(|m| Mount {
                name: m.text("Name"),
                source: m.text("Source"),
                destination: m.text("Destination"),
                r#type: m.text("Type"),
                rw: m["RW"].as_bool().unwrap_or_default(),
            })
            .collect(),
    }
}

pub fn containers() -> Result<Vec<Container>> {
    snapshot().run(read_containers)
}

fn read_containers() -> Result<Vec<Container>> {
    let output = cli::read(
        &[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--format",
            "{{.ID}} {{.Status}}",
        ],
        30,
    )?;
    let rows: Vec<_> = output
        .stdout
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect();
    let ids: Vec<_> = rows.iter().map(|&(id, _)| id).collect();
    let statuses: HashMap<_, _> = rows.into_iter().collect();
    let objects = inspect_many("container", &ids)?;
    Ok(objects
        .iter()
        .map(|c| {
            let status = statuses
                .get(c.s("Id"))
                .copied()
                .unwrap_or(c["State"].s("Status"));
            container(c, status)
        })
        .collect())
}

fn parse_stats(row: &Value) -> Stats {
    let pair = |value: &str| {
        value
            .split_once('/')
            .map(|(a, b)| (bytes(a), bytes(b)))
            .unwrap_or_default()
    };
    let percent = |value: &str| value.trim_end_matches('%').parse().unwrap_or_default();
    let (memory, limit) = pair(row.s("MemUsage"));
    let (net_in, net_out) = pair(row.s("NetIO"));
    let (block_in, block_out) = pair(row.s("BlockIO"));
    Stats {
        id: row.text("ID"),
        cpu: percent(row.s("CPUPerc")),
        memory,
        limit,
        memory_percent: percent(row.s("MemPerc")),
        net_in,
        net_out,
        block_in,
        block_out,
        pids: row.count("PIDs"),
    }
}

pub fn stats() -> Result<Vec<Stats>> {
    let data = rows(
        &["stats", "--no-stream", "--no-trunc", "--format", JSON],
        30,
    )?;
    Ok(data.iter().map(parse_stats).collect())
}

fn merge_logs(stdout: &str, stderr: &str) -> Vec<LogLine> {
    let mut lines = Vec::new();
    for (text, stream) in [(stdout, "stdout"), (stderr, "stderr")] {
        for line in text.lines() {
            let (timestamp, message) = line
                .split_once(' ')
                .filter(|(t, _)| t.ends_with('Z') && t.contains('T'))
                .unwrap_or(("", line));
            lines.push(LogLine {
                timestamp: timestamp.to_owned(),
                stream: stream.to_owned(),
                message: strip_ansi(message),
            });
        }
    }
    // Docker emits RFC 3339 UTC with nine fractional digits. Preserve sub-millisecond ordering.
    lines.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    lines
}

pub fn logs(id: &str, tail: usize, since: &str) -> Result<Vec<LogLine>> {
    logs_cancellable(id, tail, since, || false)
}

pub fn logs_cancellable(
    id: &str,
    tail: usize,
    since: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Vec<LogLine>> {
    static RANGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[0-9]+(?:\.[0-9]+)?|(?:[0-9]+[hms])+)$").unwrap());
    ensure!(
        (1..=10_000).contains(&tail),
        "Choose between 1 and 10,000 log lines."
    );
    let limit = tail.to_string();
    let mut args = vec!["container", "logs", "--timestamps", "--tail", &limit];
    if !since.is_empty() {
        ensure!(
            since.len() <= 64
                && (RANGE.is_match(since) || chrono::DateTime::parse_from_rfc3339(since).is_ok()),
            "Invalid log time range."
        );
        args.extend(["--since", since]);
    }
    args.extend(["--", identifier(id, "container")?]);
    let output = cli::run_cancellable(&args, 30, cancelled)?;
    Ok(merge_logs(&output.stdout, &output.stderr))
}

pub fn images() -> Result<Vec<Image>> {
    snapshot().run(read_images)
}

// A tag can move while a stopped container still references the old image.
// Compare the complete IDs from --no-trunc and inspect, never tags or short IDs.
fn image_key(id: &str) -> &str {
    id.strip_prefix("sha256:").unwrap_or(id)
}

fn image_usage(rows: &[Value]) -> Result<HashMap<&str, usize>> {
    let mut usage = HashMap::<_, usize>::new();
    for row in rows {
        let count = row["Containers"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .or_else(|| row.s("Containers").trim().parse().ok());
        if let Some(count) = count {
            // Every tag of an image reports the same total. Never add them up.
            let total = usage.entry(image_key(row.s("ID"))).or_default();
            *total = (*total).max(count);
        }
    }
    // Some CLIs return N/A. Only fetch the inventory if no tag supplied a
    // count for that ID, and keep the counts supplied for other images.
    let mut missing: HashMap<_, _> = rows
        .iter()
        .map(|row| image_key(row.s("ID")))
        .filter(|id| !id.is_empty() && !usage.contains_key(id))
        .map(|id| (id, 0))
        .collect();
    if !missing.is_empty() {
        for container in containers()? {
            if let Some(count) = missing.get_mut(image_key(&container.image_id)) {
                *count += 1;
            }
        }
        usage.extend(missing);
    }
    Ok(usage)
}

fn read_images() -> Result<Vec<Image>> {
    let data = rows(
        &["image", "ls", "--digests", "--no-trunc", "--format", JSON],
        30,
    )?;
    let usage = image_usage(&data)?;
    Ok(data
        .iter()
        .map(|row| Image {
            id: row.text("ID"),
            repository: row.text("Repository"),
            tag: row.text("Tag"),
            digest: row.text("Digest"),
            created: iso(row.s("CreatedAt")),
            size: bytes(row.s("Size")),
            containers: usage
                .get(image_key(row.s("ID")))
                .copied()
                .unwrap_or_default(),
        })
        .collect())
}

pub fn image_history(id: &str) -> Result<Vec<Layer>> {
    let data = rows(
        &[
            "image",
            "history",
            "--no-trunc",
            "--format",
            JSON,
            "--",
            image_ref(id)?,
        ],
        30,
    )?;
    Ok(data
        .iter()
        .map(|row| Layer {
            id: row.text("ID"),
            created: iso(row.s("CreatedAt")),
            created_by: row.text("CreatedBy"),
            size: bytes(row.s("Size")),
            comment: row.text("Comment"),
        })
        .collect())
}

pub fn builds() -> Result<Vec<Build>> {
    let data = rows(
        &["buildx", "history", "ls", "--format", "json", "--no-trunc"],
        30,
    )?;
    Ok(data.iter().map(build_from_row).collect())
}

fn build_from_row(row: &Value) -> Build {
    Build {
        ref_id: row.text("ref"),
        name: if row.s("name").is_empty() {
            row.text("ref")
        } else {
            row.text("name")
        },
        status: row.text("status"),
        created: iso(row.s("created_at")),
        completed: iso(row.s("completed_at")),
        total_steps: row.count("total_steps"),
        completed_steps: row.count("completed_steps"),
        cached_steps: row.count("cached_steps"),
    }
}

// Buildx lists builder/node/id but history rm addresses a record by its last
// component. Resolve against the entire inventory, even when the UI is filtered.
pub fn unique_builds(builds: &[Build]) -> impl Iterator<Item = &Build> {
    let mut counts = HashMap::new();
    for build in builds {
        let id = build.ref_id.rsplit('/').next().unwrap_or_default();
        *counts.entry(id).or_insert(0usize) += 1;
    }
    builds
        .iter()
        .filter(move |build| counts[build.ref_id.rsplit('/').next().unwrap_or_default()] == 1)
}

pub fn removable_builds(builds: &[Build]) -> HashMap<&str, &Build> {
    unique_builds(builds)
        .filter(|build| {
            build_id(&build.ref_id).is_ok()
                && matches!(
                    build.status.to_ascii_lowercase().as_str(),
                    "completed" | "succeeded" | "failed" | "error" | "canceled" | "cancelled"
                )
        })
        .map(|build| (build.ref_id.as_str(), build))
        .collect()
}

pub fn build_logs(ref_id: &str) -> Result<String> {
    build_logs_cancellable(ref_id, || false)
}

pub fn build_logs_cancellable(ref_id: &str, cancelled: impl Fn() -> bool) -> Result<String> {
    let output = cli::run_cancellable(
        &[
            "buildx",
            "history",
            "logs",
            "--progress",
            "plain",
            "--",
            build_id(ref_id)?,
        ],
        30,
        cancelled,
    )?;
    Ok(strip_ansi(&(output.stdout + &output.stderr)))
}
