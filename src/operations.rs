use crate::{
    AppWindow, State, View, details, docker, logs, navigate, notice, persist, refresh,
    resources::{bytes, image_ref, model, short, strings},
    work,
};
use anyhow::{Context, Result, ensure};
use slint::{ComponentHandle, Model};

pub fn close_detail(ui: &AppWindow) {
    logs::deactivate(ui);
    let v = ui.global::<View>();
    v.set_detail("".into());
    v.set_detail_id("".into());
    v.set_detail_key("".into());
    v.set_tab("".into());
    v.set_body("".into());
    v.set_files(Default::default());
    v.set_maximized(false);
}

pub fn tab(ui: &AppWindow, state: &State, tab: &str) {
    let view = ui.global::<View>();
    details::open(ui, tab);
    if view.get_page() == 0 && tab == "Logs" {
        logs::refresh(
            ui,
            &state.borrow().containers,
            view.get_detail_key().as_str(),
        );
    } else {
        logs::deactivate(ui);
        if tab == "Stats" {
            crate::stats::select(ui);
            view.set_body(state.borrow().stats_error.as_str().into());
        }
    }
}

fn open(ui: &AppWindow, state: &State, key: &str, action: &str) {
    let view = ui.global::<View>();
    let Some(item) = view.get_rows().iter().find(|r| r.key == key) else {
        return;
    };
    let tabs: &[&str] = match view.get_page() {
        0 => &[
            "Overview", "Logs", "Inspect", "Exec", "Files", "Stats", "Mounts",
        ],
        1 => &["Overview", "Inspect", "Layers", "Containers"],
        3 => &["Overview", "Inspect", "Containers"],
        4 => &["Overview", "Logs", "Inspect"],
        _ => return,
    };
    view.set_detail(item.name);
    view.set_detail_id(if item.subtitle.is_empty() {
        short(key).into()
    } else {
        item.subtitle
    });
    view.set_detail_key(key.into());
    view.set_tabs(strings(tabs));
    tab(
        ui,
        state,
        if action == "open" { "Overview" } else { action },
    );
}

fn dialog(ui: &AppWindow, kind: &str, key: &str, prompt: &str, confirm: &str) {
    let v = ui.global::<View>();
    v.set_input("".into());
    v.set_env("".into());
    v.set_ports("".into());
    v.set_command("".into());
    v.set_name("".into());
    v.set_mounts("".into());
    v.set_reason("".into());
    v.set_prompt(prompt.into());
    v.set_target(key.into());
    v.set_confirm(confirm.into());
    v.set_dialog(kind.into());
}

pub fn handle(ui: &AppWindow, state: &State, action: &str, key: &str) {
    let v = ui.global::<View>();
    let page = v.get_page();
    match action {
        "back" => close_detail(ui),
        "open" | "Inspect" | "Logs" | "Exec" | "Stats" => open(ui, state, key, action),
        "select" | "clear" | "expand" => {
            let mut d = state.borrow_mut();
            match action {
                "select" => d.toggle_select(key),
                "clear" => d.selected.clear(),
                _ => {
                    if !d.collapsed.remove(key) {
                        d.collapsed.insert(key.into());
                    }
                }
            }
            d.render(ui);
        }
        "port" => {
            let d = state.borrow();
            if let Some(port) = d
                .containers
                .iter()
                .find(|c| c.id == key)
                .and_then(|c| c.ports.iter().find(|p| p.protocol == "tcp"))
            {
                let host = match port.host.as_str() {
                    "0.0.0.0" | "::" | "" => "127.0.0.1".to_owned(),
                    addr if addr.contains(':') => format!("[{addr}]"),
                    addr => addr.to_string(),
                };
                let url = format!("http://{host}:{}", port.public);
                work(
                    ui,
                    move || std::process::Command::new("xdg-open").arg(url).status(),
                    |ui, r| {
                        if !r.is_ok_and(|s| s.success()) {
                            notice(ui, "Unable to open this port in the default browser.", true)
                        }
                    },
                );
            }
        }
        "dir" | "file" => details::browse(ui, key, action == "dir"),
        "up" => {
            let folder = v.get_folder();
            let parent = std::path::Path::new(folder.as_str())
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("/");
            details::browse(ui, parent, true);
        }
        "terminal" => details::terminal(ui, key),
        "copy" | "copy-id" => {
            let text = if action == "copy" {
                key.to_string()
            } else {
                v.get_detail_key().to_string()
            };
            ui.invoke_copy(text.into());
            notice(ui, "Copied to clipboard", false);
        }
        "settings" => {
            let d = state.borrow();
            let e = &d.engine;
            let text = if e.version.is_empty() {
                "Docker Engine unavailable".to_string()
            } else {
                format!(
                    "Docker Engine {}   ·   Context {}\n{}   ·   {}   ·   {}\n{} CPUs   ·   {} memory",
                    e.version,
                    e.context,
                    e.name,
                    e.os,
                    e.arch,
                    e.cpus,
                    bytes(e.memory)
                )
            };
            dialog(ui, action, key, &text, "Save");
        }
        _ if v.get_busy() => notice(ui, "A Docker operation is already in progress.", true),
        "build" => work(
            ui,
            || {
                rfd::FileDialog::new()
                    .set_title("Choose the folder containing your Dockerfile")
                    .pick_folder()
            },
            |ui, path| {
                if let Some(path) = path {
                    let Some(dir) = path.to_str() else {
                        notice(ui, "The selected directory name is not UTF-8.", true);
                        return;
                    };
                    let view = ui.global::<View>();
                    if view.get_page() == 4 && view.get_dialog().is_empty() {
                        dialog(
                            ui,
                            "build",
                            dir,
                            "Buildx will send this folder to the active builder, run its Dockerfile and load the resulting image into Docker. Choose a trusted folder. An existing tag may be replaced.",
                            "Build",
                        );
                    }
                }
            },
        ),
        "clone" => dialog(
            ui,
            "clone",
            key,
            &format!(
                "Copy {key} to a new local volume. Stop writers first. A temporary network-disabled container mounts the source read-only. Docker may pull docker.io/library/alpine:3.22. An incomplete copy can remain if cloning fails."
            ),
            "Clone",
        ),
        "export" => {
            let volume = key.to_owned();
            let filename = format!("{volume}.tar");
            work(
                ui,
                move || {
                    rfd::FileDialog::new()
                        .set_title("Export to a new .tar archive")
                        .set_file_name(filename)
                        .save_file()
                },
                move |ui, path| {
                    let view = ui.global::<View>();
                    if let Some(path) = path
                        && view.get_page() == 3
                        && view.get_dialog().is_empty()
                    {
                        let Some(path) = path.to_str() else {
                            notice(ui, "The selected path is not UTF-8.", true);
                            return;
                        };
                        dialog(
                            ui,
                            "export",
                            &volume,
                            &format!(
                                "Create a new tar archive of {volume}. Stop writers first. A temporary network-disabled container mounts the volume read-only. Docker may pull docker.io/library/alpine:3.22."
                            ),
                            "Export",
                        );
                        view.set_input(path.into());
                    }
                },
            );
        }
        "create" => dialog(
            ui,
            action,
            key,
            "Create a local volume in the active Docker context.",
            "Create",
        ),
        "pull" => dialog(
            ui,
            action,
            key,
            "Enter the image reference, including an optional registry and tag.",
            "Pull",
        ),
        "tag" => dialog(ui, action, key, &format!("Add a tag to {key}."), "Tag"),
        "run" => {
            dialog(
                ui,
                action,
                key,
                "Use a local image. Published ports bind to 127.0.0.1.",
                "Run",
            );
            v.set_input(key.into());
            v.set_choices(model(
                state
                    .borrow()
                    .images
                    .iter()
                    .map(|i| image_ref(i).into())
                    .collect(),
            ));
            work(ui, docker::images, |ui, result| {
                let v = ui.global::<View>();
                if v.get_dialog() == "run"
                    && let Ok(images) = result
                {
                    v.set_choices(model(images.iter().map(|i| image_ref(i).into()).collect()));
                }
            });
        }
        "delete" => {
            let d = state.borrow();
            let ids = d.ids(key);
            if ids.is_empty() {
                return;
            }
            let names = ids
                .iter()
                .map(|k| {
                    if page == 0 {
                        d.containers
                            .iter()
                            .find(|c| c.id == *k)
                            .map_or(k.as_str(), |c| c.name.as_str())
                    } else {
                        k.as_str()
                    }
                })
                .collect::<Vec<_>>();
            let risk = match page {
                3 => "All data in these volumes will be permanently lost.",
                4 => "The selected build history will be permanently deleted.",
                0 => {
                    "Stop containers before deleting them. Writable container layers will be lost. Volumes are kept."
                }
                _ => {
                    "The selected image references will be removed. Docker protects images in use."
                }
            };
            dialog(
                ui,
                action,
                &ids.join("\n"),
                &format!("{risk}\n\n{}", names.join("\n")),
                "Delete",
            );
        }
        "start" | "stop" | "pause" | "unpause" | "restart" => {
            let d = state.borrow();
            let mut jobs = vec![];
            for id in d.ids(key) {
                let Some(c) = d.containers.iter().find(|c| c.id == id) else {
                    continue;
                };
                let verb = match (action, c.state.as_str()) {
                    ("start", "running") | ("pause", "paused") | ("stop", "exited" | "created") => {
                        continue;
                    }
                    ("unpause", "paused") | ("start", "paused") => "unpause",
                    ("unpause", _) | ("pause", "exited" | "created") => continue,
                    _ => action,
                };
                jobs.push((id, verb.to_owned()));
            }
            if jobs.is_empty() {
                notice(ui, "No matching containers for this action.", false);
                return;
            }
            drop(d);
            run(ui, state, "", move || {
                for (id, verb) in jobs {
                    docker::container_action(&id, &verb)?;
                }
                Ok("Container state updated".to_owned())
            });
        }
        _ => {}
    }
}

fn run(
    ui: &AppWindow,
    state: &State,
    kind: &str,
    job: impl FnOnce() -> Result<String> + Send + 'static,
) {
    let v = ui.global::<View>();
    let state = state.clone();
    let kind = kind.to_string();
    v.set_busy(true);
    v.set_reason("".into());
    work(ui, job, move |ui, result| {
        let v = ui.global::<View>();
        v.set_busy(false);
        match result {
            Ok(message) => {
                v.set_dialog("".into());
                v.set_env("".into());
                state.borrow_mut().selected.clear();
                if kind == "delete" {
                    close_detail(ui);
                }
                if kind == "run" {
                    navigate(ui, &state, 0)
                } else {
                    refresh(ui, &state, true)
                }
                notice(ui, &message, false);
            }
            Err(e) => {
                if !kind.is_empty() && v.get_dialog() == kind.as_str() {
                    v.set_reason(format!("{e:#}").into());
                } else {
                    notice(ui, &format!("{e:#}"), true);
                }
                refresh(ui, &state, true);
            }
        }
    });
}

fn parse_run(ports: &str, mounts: &str, command: &str) -> Result<docker::RunOptions> {
    let mut config = docker::RunOptions {
        command: shell_words::split(command).context("Check command quotes")?,
        ..Default::default()
    };
    for value in ports.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (pair, protocol) = value.split_once('/').unwrap_or((value, "tcp"));
        let (host, port) = pair.split_once(':').unwrap_or(("", pair));
        config.ports.push(docker::RunPort {
            host: if host.is_empty() {
                0
            } else {
                host.parse().context("Invalid host port")?
            },
            container: port.parse().context("Invalid container port")?,
            protocol: protocol.into(),
        });
    }
    for value in mounts.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let parts = value.split(':').collect::<Vec<_>>();
        ensure!(
            matches!(parts.as_slice(), [_, _] | [_, _, "ro" | "rw"]),
            "Use volume:/container/path[:ro] for mounts."
        );
        config.volumes.push(docker::RunVolume {
            name: parts[0].into(),
            destination: parts[1].into(),
            read_only: parts.get(2) == Some(&"ro"),
        });
    }
    Ok(config)
}

pub fn submit(ui: &AppWindow, state: &State) {
    let v = ui.global::<View>();
    if v.get_busy() {
        return;
    }
    let kind = v.get_dialog();
    let page = v.get_page();
    let target = v.get_target().to_string();
    let input = v.get_input().trim().to_owned();
    match kind.as_str() {
        "settings" => {
            persist(ui);
            v.set_dialog("".into());
            state.borrow_mut().render(ui);
        }
        "delete" => run(ui, state, &kind, move || {
            for id in target.lines() {
                match page {
                    0 => docker::container_action(id, "delete"),
                    1 => docker::remove_image(id),
                    3 => docker::remove_volume(id),
                    4 => docker::remove_build(id),
                    _ => anyhow::bail!("Invalid resource."),
                }?;
            }
            Ok("Deleted selected resources".into())
        }),
        "run" => {
            let mut config = match parse_run(&v.get_ports(), &v.get_mounts(), &v.get_command()) {
                Ok(c) => c,
                Err(e) => {
                    v.set_reason(e.to_string().into());
                    return;
                }
            };
            config.image = input;
            config.name = v.get_name().trim().to_owned();
            config.env = v
                .get_env()
                .lines()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .collect();
            run(ui, state, &kind, move || {
                docker::run_image(&config).map(|id| format!("Started container {}", short(&id)))
            });
        }
        "build" => run(ui, state, &kind, move || {
            docker::build_image(&target, &input).map(|_| "Build completed".into())
        }),
        "clone" => run(ui, state, &kind, move || {
            crate::volume_tools::clone_volume(&target, &input)
                .map(|_| format!("Cloned volume {input}"))
        }),
        "export" => {
            let path = std::path::PathBuf::from(v.get_input().as_str());
            run(ui, state, &kind, move || {
                crate::volume_tools::export(&target, &path).map(|_| "Volume exported".into())
            })
        }
        "tag" => run(ui, state, &kind, move || {
            docker::tag_image(&target, &input).map(|_| format!("Tagged {input}"))
        }),
        "pull" => run(ui, state, &kind, move || {
            docker::pull_image(&input).map(|_| format!("Pulled {input}"))
        }),
        "create" => run(ui, state, &kind, move || {
            docker::create_volume(&input).map(|name| format!("Created volume {name}"))
        }),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn run_arguments() {
        let cfg = parse_run(
            "8000:80, 53/udp",
            "data:/var/cache:ro,repo:/repo",
            r#"printf "%s %s" hello world"#,
        )
        .unwrap();
        assert_eq!(cfg.command, ["printf", "%s %s", "hello", "world"]);
        assert!(cfg.volumes[0].read_only);
        assert_eq!(cfg.ports[1].host, 0);
        assert_eq!(cfg.ports[1].protocol, "udp");
        assert!(parse_run("65536:80", "", "").is_err());
        assert!(parse_run("", "abc:/bad:no", "").is_err());
    }
}
