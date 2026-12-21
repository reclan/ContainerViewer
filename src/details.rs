//! Per-resource tabs. Keep Docker I/O off the Slint event loop.
use crate::{AppWindow, Item, View, docker};
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use serde_json::Value;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{
    fmt::Write,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    thread,
};

// Two requests can target the same page, key and tab but different directories.
static REVISION: AtomicU64 = AtomicU64::new(0);

enum Content {
    Text(String),
    Directory(String, Vec<docker::FileEntry>),
    Inspection(Vec<(&'static str, String)>, String),
}

fn load(ui: &AppWindow, task: impl FnOnce(i32, &str, &str) -> Result<Content> + Send + 'static) {
    let view = ui.global::<View>();
    let page = view.get_page();
    let key = view.get_detail_key().to_string();
    let tab = view.get_tab().to_string();
    let revision = REVISION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    view.set_body("Loading…".into());
    let weak = ui.as_weak();
    let session = docker::snapshot();
    let generation = view.get_generation();
    thread::spawn(move || {
        let result = session.run(|| task(page, &key, &tab));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let view = ui.global::<View>();
            if view.get_generation() != generation
                || REVISION.load(Ordering::Relaxed) != revision
                || view.get_page() != page
                || view.get_detail_key() != key.as_str()
                || view.get_tab() != tab.as_str()
            {
                return;
            }
            match result {
                Ok(Content::Text(body)) => view.set_body(body.into()),
                Ok(Content::Inspection(rows, raw)) => {
                    let items: Vec<_> = rows
                        .into_iter()
                        .map(|(name, value)| Item {
                            name: name.into(),
                            info: if value.is_empty() {
                                "—".into()
                            } else {
                                value.into()
                            },
                            ..Default::default()
                        })
                        .collect();
                    view.set_inspection(ModelRc::new(VecModel::from(items)));
                    view.set_body(raw.into());
                }
                Ok(Content::Directory(folder, entries)) => {
                    let prefix = folder.trim_end_matches('/');
                    let files: Vec<_> = entries
                        .into_iter()
                        .map(|entry| Item {
                            key: format!("{prefix}/{}", entry.name).into(),
                            name: entry.name.into(),
                            group: entry.is_dir,
                            info: entry.mode.into(),
                            extra: if entry.is_dir {
                                "—".into()
                            } else {
                                size(entry.size).into()
                            },
                            ..Default::default()
                        })
                        .collect();
                    view.set_files(ModelRc::new(VecModel::from(files)));
                    view.set_body(Default::default());
                }
                Err(error) => view.set_body(format!("{error:#}").into()),
            }
        });
    });
}

const EXEC: &str = "Choose a shell installed in this container to open it in a desktop terminal.\n\
    The session runs as the container’s configured user. Type exit to close it.";

pub fn open(ui: &AppWindow, tab: &str) {
    REVISION.fetch_add(1, Ordering::Relaxed);
    let view = ui.global::<View>();
    view.set_tab(tab.into());
    view.set_files(Default::default());
    view.set_inspection(Default::default());
    view.set_body(Default::default());
    match (view.get_page(), tab) {
        (0, "Logs" | "Stats") => {}
        (0, "Inspect") => load(ui, |_, key, _| {
            let value = docker::inspect("container", key)?;
            Ok(Content::Inspection(
                container_inspection(&value),
                serde_json::to_string_pretty(&value)?,
            ))
        }),
        (0, "Exec") => view.set_body(EXEC.into()),
        (0, "Files") => browse(ui, "/", true),
        _ => load(ui, |page, key, tab| {
            Ok(Content::Text(render(page, key, tab)?))
        }),
    }
}

pub fn browse(ui: &AppWindow, path: &str, is_dir: bool) {
    let view = ui.global::<View>();
    if view.get_page() != 0 || view.get_tab() != "Files" {
        return;
    }
    let path = path.to_owned();
    if is_dir {
        view.set_folder(path.as_str().into());
        view.set_files(Default::default());
    }
    load(ui, move |_, key, _| {
        if is_dir {
            let entries = docker::files(key, &path)?;
            Ok(Content::Directory(path, entries))
        } else {
            let text = docker::read_file(key, &path)?;
            Ok(Content::Text(if text.is_empty() {
                "Empty file".into()
            } else {
                text
            }))
        }
    });
}

pub fn terminal(ui: &AppWindow, shell: &str) {
    let view = ui.global::<View>();
    if view.get_page() != 0 || view.get_tab() != "Exec" {
        return;
    }
    let message = format!("{EXEC}\n\nOpening {shell} in a desktop terminal…");
    let shell = shell.to_owned();
    load(ui, move |_, key, _| {
        launch_terminal(key, &shell)?;
        Ok(Content::Text(EXEC.into()))
    });
    view.set_body(message.into());
}

fn launch_terminal(id: &str, shell: &str) -> Result<()> {
    ensure!(
        !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit()),
        "Invalid container ID."
    );
    ensure!(
        matches!(
            shell.strip_prefix("/bin/").unwrap_or(shell),
            "sh" | "bash" | "ash" | "zsh" | "fish"
        ),
        "Choose a supported shell."
    );
    for (terminal, flag) in [
        ("xdg-terminal-exec", "--"),
        ("ptyxis", "--"),
        ("gnome-terminal", "--"),
        ("x-terminal-emulator", "-e"),
        ("konsole", "-e"),
        ("xterm", "-e"),
    ] {
        // A terminal emulator creates the TTY. Pass each argument separately,
        // without invoking a shell on the host or interpolating a command string.
        let status = docker::terminal_command(terminal, flag)?
            .args(["exec", "-it", "--", id, shell])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("Cannot launch {terminal}")),
            Ok(result) => {
                ensure!(
                    result.success(),
                    "Terminal exited with {result}. Verify that the container is running and {shell} is installed."
                );
                return Ok(());
            }
        }
    }
    bail!("No supported desktop terminal was found. Install a terminal emulator to open a shell.")
}

fn render(page: i32, key: &str, tab: &str) -> Result<String> {
    let kind = match page {
        0 => "container",
        1 => "image",
        3 => "volume",
        4 => "build",
        _ => bail!("Unknown resource type."),
    };
    match (kind, tab) {
        (_, "Inspect") => Ok(serde_json::to_string_pretty(&docker::inspect(kind, key)?)?),
        ("container", "Overview") => Ok(container_summary(&docker::inspect(kind, key)?)),
        ("container", "Mounts") => Ok(mounts(&docker::inspect(kind, key)?)),
        ("image", "Overview") => Ok(image_summary(&docker::inspect(kind, key)?)),
        ("image", "Layers") => Ok(layers(&docker::image_history(key)?)),
        ("image", "Containers") => {
            let image = docker::inspect(kind, key)?;
            let id = image["Id"].as_str().context("Image ID unavailable")?;
            Ok(related(&docker::containers()?, id, false))
        }
        ("volume", "Containers") => Ok(related(&docker::containers()?, key, true)),
        ("volume", "Overview") => {
            let volume = docker::volumes()?
                .into_iter()
                .find(|v| v.name == key)
                .context("Volume not found")?;
            Ok(fields(&[
                ("Name", volume.name),
                ("Driver", volume.driver),
                ("Scope", volume.scope),
                ("Created", date(&volume.created)),
                (
                    "Size",
                    volume.size.map(size).unwrap_or_else(|| "Unknown".into()),
                ),
                (
                    "Containers",
                    volume
                        .links
                        .map(|count| count.to_string())
                        .unwrap_or_else(|| "Unknown".into()),
                ),
                ("Project", volume.project),
                ("Mountpoint", volume.mountpoint),
            ]))
        }
        ("build", "Overview") => Ok(build_summary(&docker::inspect(kind, key)?)),
        ("build", "Logs") => {
            let text = docker::build_logs(key)?;
            Ok(if text.is_empty() {
                "No build output recorded.".into()
            } else {
                text
            })
        }
        _ => bail!("Unknown {kind} tab."),
    }
}

fn date(value: &str) -> String {
    if value.starts_with("0001-01-01") {
        return String::new();
    }
    DateTime::parse_from_rfc3339(value)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        })
        .unwrap_or_default()
}

fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB"] {
        if value < 1024.0 {
            return format!(
                "{} {unit}",
                format!("{value:.2}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
            );
        }
        value /= 1024.0;
    }
    format!("{value:.2} EiB")
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn fields(rows: &[(&str, String)]) -> String {
    let mut output = String::new();
    for (label, value) in rows {
        if !value.is_empty() {
            let _ = writeln!(output, "{label:18}{value}");
        }
    }
    output
}

fn keys(v: &Value) -> String {
    v.as_object()
        .into_iter()
        .flat_map(|o| o.keys().map(String::as_str))
        .collect::<Vec<_>>()
        .join(", ")
}

fn container_inspection(c: &Value) -> Vec<(&'static str, String)> {
    let config = &c["Config"];
    let networks = c["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, net)| {
            let addresses = ["IPAddress", "GlobalIPv6Address"]
                .into_iter()
                .filter_map(|key| net[key].as_str())
                .filter(|value| !value.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if addresses.is_empty() {
                name.clone()
            } else {
                format!("{name} ({addresses})")
            }
        })
        .collect::<Vec<_>>()
        .join("  ·  ");
    // Quote arguments for display only. Prefer the actual executable and
    // argument vector over the default command stored in the image.
    fn args(value: &Value) -> impl Iterator<Item = &str> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    }
    let command = if let Some(path) = c["Path"].as_str().filter(|s| !s.is_empty()) {
        shell_words::join(std::iter::once(path).chain(args(&c["Args"])))
    } else {
        shell_words::join(args(&config["Entrypoint"]).chain(args(&config["Cmd"])))
    };
    // Keep values in raw JSON, where users can choose to reveal secrets.
    let environment = args(&config["Env"])
        .filter_map(|entry| entry.split_once('=').map(|(name, _)| name))
        .collect::<Vec<_>>()
        .join("  ·  ");
    vec![
        ("Container ID", text(&c["Id"])),
        ("Image", text(&config["Image"])),
        (
            "Network / IP",
            if networks.is_empty() {
                text(&c["HostConfig"]["NetworkMode"])
            } else {
                networks
            },
        ),
        ("Command", command),
        ("Environment keys", environment),
    ]
}

// Only selected operational metadata appears outside Inspect. In particular,
// environment variables, command arguments and arbitrary labels stay out of summaries.
fn container_summary(c: &Value) -> String {
    let state = &c["State"];
    let config = &c["Config"];
    let host = &c["HostConfig"];
    let cpu = host["NanoCpus"].as_u64().unwrap_or_default();
    let quota = host["CpuQuota"].as_u64().unwrap_or_default();
    let period = host["CpuPeriod"].as_u64().unwrap_or_default();
    let cores = if cpu > 0 {
        cpu as f64 / 1e9
    } else if quota > 0 {
        quota as f64 / if period > 0 { period } else { 100_000 } as f64
    } else {
        0.0
    };
    let memory = host["Memory"].as_u64().unwrap_or_default();
    let mut body = fields(&[
        ("Container ID", text(&c["Id"])),
        ("Image", text(&config["Image"])),
        ("State", text(&state["Status"])),
        ("Health", text(&state["Health"]["Status"])),
        ("Created", date(&text(&c["Created"]))),
        ("Started", date(&text(&state["StartedAt"]))),
        ("Finished", date(&text(&state["FinishedAt"]))),
        (
            "Exit code",
            if state["Status"] == "exited" {
                state["ExitCode"].to_string()
            } else {
                String::new()
            },
        ),
        (
            "Project",
            text(&config["Labels"]["com.docker.compose.project"]),
        ),
        (
            "Service",
            text(&config["Labels"]["com.docker.compose.service"]),
        ),
        ("Restart policy", text(&host["RestartPolicy"]["Name"])),
        (
            "Restarts",
            c["RestartCount"].as_u64().unwrap_or_default().to_string(),
        ),
        (
            "CPU limit",
            if cores > 0.0 {
                format!("{cores} CPUs")
            } else {
                "Not set".into()
            },
        ),
        (
            "Memory limit",
            if memory > 0 {
                size(memory)
            } else {
                "Not set".into()
            },
        ),
        ("Networks", keys(&c["NetworkSettings"]["Networks"])),
    ]);
    for (port, bindings) in c["NetworkSettings"]["Ports"]
        .as_object()
        .into_iter()
        .flatten()
    {
        for binding in bindings.as_array().into_iter().flatten() {
            let host = text(&binding["HostIp"]);
            let host = if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            };
            let _ = writeln!(
                body,
                "{:18}{host}:{} → {port}",
                "Published port",
                text(&binding["HostPort"])
            );
        }
    }
    body
}

fn mounts(c: &Value) -> String {
    let mut body = String::new();
    for mount in c["Mounts"].as_array().into_iter().flatten() {
        let mode = if mount["RW"] == true {
            "Read/write"
        } else {
            "Read-only"
        };
        let _ = writeln!(
            body,
            "{}",
            fields(&[
                ("Container", text(&mount["Destination"])),
                ("Type", text(&mount["Type"])),
                ("Access", mode.into()),
                ("Volume", text(&mount["Name"])),
                ("Source", text(&mount["Source"])),
            ])
        );
    }
    if body.is_empty() {
        "No mounts for this container.".into()
    } else {
        body
    }
}

fn image_summary(v: &Value) -> String {
    let tags = v["RepoTags"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    fields(&[
        ("Image ID", text(&v["Id"])),
        ("Tags", tags),
        ("Created", date(&text(&v["Created"]))),
        ("OS", text(&v["Os"])),
        ("Architecture", text(&v["Architecture"])),
        ("Size", size(v["Size"].as_u64().unwrap_or_default())),
        (
            "Layers",
            v["RootFS"]["Layers"]
                .as_array()
                .map_or(0, Vec::len)
                .to_string(),
        ),
        ("Exposed ports", keys(&v["Config"]["ExposedPorts"])),
        ("Volumes", keys(&v["Config"]["Volumes"])),
        ("Working directory", text(&v["Config"]["WorkingDir"])),
    ])
}

fn build_summary(v: &Value) -> String {
    fields(&[
        ("Reference", text(&v["Ref"])),
        ("Status", text(&v["Status"])),
        ("Started", date(&text(&v["StartedAt"]))),
        ("Finished", date(&text(&v["CompletedAt"]))),
        (
            "Duration",
            v["Duration"]
                .as_u64()
                .map(|d| format!("{:.2} s", d as f64 / 1e9))
                .unwrap_or_default(),
        ),
        (
            "Steps",
            format!(
                "{} of {} complete",
                v["NumCompletedSteps"].as_u64().unwrap_or_default(),
                v["NumTotalSteps"].as_u64().unwrap_or_default()
            ),
        ),
        (
            "Cached steps",
            v["NumCachedSteps"].as_u64().unwrap_or_default().to_string(),
        ),
        (
            "Materials",
            v["Materials"].as_array().map_or(0, Vec::len).to_string(),
        ),
        (
            "Attachments",
            v["Attachments"].as_array().map_or(0, Vec::len).to_string(),
        ),
    ])
}

fn layers(items: &[docker::Layer]) -> String {
    if items.is_empty() {
        return "No layers found.".into();
    }
    let mut body = String::from(
        "Newest first\n\n     Instruction     Size          Created                     Image\n",
    );
    for (i, layer) in items.iter().enumerate() {
        // BuildKit history may contain literal ENV values or arguments to RUN.
        let command = layer
            .created_by
            .trim_start_matches("/bin/sh -c #(nop) ")
            .trim_start();
        let operation = command
            .split_whitespace()
            .next()
            .filter(|op| {
                matches!(
                    *op,
                    "ADD"
                        | "COPY"
                        | "ENV"
                        | "ARG"
                        | "WORKDIR"
                        | "ENTRYPOINT"
                        | "CMD"
                        | "EXPOSE"
                        | "USER"
                        | "VOLUME"
                        | "LABEL"
                        | "HEALTHCHECK"
                        | "SHELL"
                        | "STOPSIGNAL"
                )
            })
            .unwrap_or("RUN");
        let id: String = layer
            .id
            .trim_start_matches("sha256:")
            .chars()
            .take(12)
            .collect();
        let _ = writeln!(
            body,
            "{:>3}  {operation:16}{:14}{:28}{id}",
            i + 1,
            size(layer.size),
            date(&layer.created)
        );
    }
    body
}

fn related(items: &[docker::Container], key: &str, volume: bool) -> String {
    let mut body = String::new();
    for c in items {
        let paths: Vec<_> = c
            .mounts
            .iter()
            .filter(|m| m.r#type == "volume" && m.name == key)
            .map(|m| format!("{} ({})", m.destination, if m.rw { "rw" } else { "ro" }))
            .collect();
        if (volume && paths.is_empty()) || (!volume && c.image_id != key) {
            continue;
        }
        let _ = writeln!(
            body,
            "{}",
            fields(&[
                ("Container", c.name.clone()),
                ("State", c.status.clone()),
                ("Project", c.project.clone()),
                ("Mounts", paths.join(", ")),
                ("ID", c.id.clone()),
            ])
        );
    }
    if body.is_empty() {
        let kind = if volume { "volume" } else { "image" };
        format!("No containers use this {kind}.")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inspection_uses_launch_arguments_and_hides_environment_values() {
        let data = json!({
            "Id":"abcdef", "Path":"app", "Args":["--file", "a b"],
            "Config": {"Image":"demo", "Env":["TOKEN=secret", "PORT=80"], "Cmd":["old"]},
            "NetworkSettings":{"Networks":{"web":{"IPAddress":"10.0.1.2","GlobalIPv6Address":"fd00::1"}}}
        });
        let rows = container_inspection(&data);
        assert_eq!(rows[2].1, "web (10.0.1.2, fd00::1)");
        assert_eq!(
            shell_words::split(&rows[3].1).unwrap(),
            ["app", "--file", "a b"]
        );
        assert_eq!(rows[4].1, "TOKEN  ·  PORT");
        assert_eq!(data["Config"]["Env"][0], "TOKEN=secret");
    }

    #[test]
    fn summaries_omit_environment_and_arguments() {
        let inspect = json!({
            "Id": "abc",
            "Config": {
                "Image":"app",
                "Env":["TOKEN=secret"],
                "Cmd":["--password","secret"],
                "Labels":{"danger":"secret", "com.docker.compose.project":"example"}
            },
            "HostConfig":{"CpuQuota":150000,"CpuPeriod":100000,"Memory":1048576},
            "NetworkSettings":{"Ports":{"3000/tcp":[{"HostIp":"::1","HostPort":"8000"}]}}
        });
        let summary = container_summary(&inspect);
        assert!(summary.contains("example"));
        assert!(summary.contains("1.5 CPUs"));
        assert!(summary.contains("1 MiB"));
        assert!(summary.contains("[::1]:8000 → 3000/tcp"));
        assert!(!summary.contains("secret"));
        assert!(!image_summary(&inspect).contains("secret"));
        assert!(!build_summary(&inspect).contains("secret"));
        let history = layers(&[docker::Layer {
            created_by: "/bin/sh -c #(nop) ENV TOKEN=secret".into(),
            ..Default::default()
        }]);
        assert!(history.contains("ENV"));
        assert!(!history.contains("secret"));
    }

    #[test]
    fn relations_use_image_ids_and_named_volume_mounts() {
        let items = [docker::Container {
            name: "web".into(),
            image_id: "sha256:abc".into(),
            mounts: vec![docker::Mount {
                name: "cache".into(),
                destination: "/cache".into(),
                r#type: "volume".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        assert!(related(&items, "cache", true).contains("/cache (ro)"));
        assert!(related(&items, "sha256:abc", false).contains("web"));
        assert!(!related(&items, "other", false).contains("web"));
    }
}
