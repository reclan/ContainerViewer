use crate::{
    AppWindow, State, View, details, docker, logs, navigate, notice, persist, refresh,
    resources::{bytes, image_ref, model, short, strings},
    work,
};
use anyhow::{Context, Result, ensure};
use slint::{ComponentHandle, Model};
use std::collections::{HashMap, HashSet};

pub fn close_detail(ui: &AppWindow) {
    logs::deactivate(ui);
    let v = ui.global::<View>();
    v.set_detail("".into());
    v.set_detail_id("".into());
    v.set_detail_key("".into());
    v.set_tab("".into());
    v.set_body("".into());
    v.set_files(Default::default());
    details::clear_inspection(&v);
    v.set_maximized(false);
    if v.get_selected() == 0 {
        v.set_can_start(false);
        v.set_can_stop(false);
        v.set_can_restart(false);
    }
}

pub fn tab(ui: &AppWindow, state: &State, tab: &str) {
    let view = ui.global::<View>();
    details::open(ui, tab);
    if view.get_page() == 4 {
        if tab != "Logs" {
            logs::deactivate(ui);
        }
        crate::builds::tab(ui, state);
    } else if view.get_page() == 0 && tab == "Logs" {
        logs::refresh(
            ui,
            &state.borrow().containers,
            view.get_detail_key().as_str(),
        );
    } else if tab != "Logs" {
        logs::deactivate(ui);
        if tab == "Stats" {
            crate::stats::select(ui);
            view.set_body(state.borrow().stats_error.as_str().into());
        }
    }
}

fn open(ui: &AppWindow, state: &State, key: &str, action: &str) {
    let view = ui.global::<View>();
    if view.get_page() == 4 {
        return crate::builds::open(ui, state, key, action);
    }
    let Some(item) = view.get_rows().iter().find(|r| r.key == key) else {
        return;
    };
    let tabs: &[&str] = match view.get_page() {
        0 => &[
            "Logs", "Inspect", "Exec", "Files", "Stats", "Overview", "Mounts",
        ],
        1 => &["Overview", "Inspect", "Layers", "Containers"],
        3 => &["Overview", "Inspect", "Containers"],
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
    state.borrow().update_commands(&view);
    tab(ui, state, if action == "open" { tabs[0] } else { action });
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
    if !v.get_dialog().is_empty() {
        return;
    }
    let page = v.get_page();
    match action {
        "back" => {
            close_detail(ui);
            if page == 4 {
                crate::builds::back(ui, state);
            }
        }
        "related" if page == 4 => crate::builds::open(ui, state, key, action),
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
            let Some((id, binding)) = key.split_once(' ') else {
                return;
            };
            let d = state.borrow();
            if !docker::local_endpoint(&d.engine.endpoint) {
                return;
            }
            if let Some(port) = d
                .containers
                .iter()
                .find(|c| c.id == id && c.state == "running")
                .and_then(|c| {
                    c.ports
                        .iter()
                        .find(|p| p.public != 0 && p.protocol == "tcp" && p.binding() == binding)
                })
            {
                let host = match port.host.as_str() {
                    "0.0.0.0" => "127.0.0.1".to_owned(),
                    "::" => "[::1]".to_owned(),
                    addr if addr.contains(':') => format!("[{addr}]"),
                    addr => addr.to_string(),
                };
                let url = format!("http://{host}:{}", port.public);
                work(
                    ui,
                    move || crate::desktop::provider().open_port(&url),
                    |ui, opened| {
                        if !opened {
                            notice(ui, "Unable to open this port in the default browser.", true)
                        }
                    },
                );
            }
        }
        "dir" | "file" => details::browse(ui, key, action == "dir"),
        "up" => {
            let folder = v.get_folder();
            let parent = folder
                .as_str()
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .filter(|parent| !parent.is_empty())
                .unwrap_or("/");
            details::browse(ui, parent, true);
        }
        "terminal" if !v.get_busy() => details::terminal(ui, key),
        "copy" | "copy-text" | "copy-id" => {
            let text = if action != "copy-id" {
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
            || crate::desktop::provider().choose_build_directory(),
            |ui, path| {
                if let Some(path) = path {
                    let Some(dir) = path.to_str() else {
                        notice(ui, "The selected directory name is not UTF-8.", true);
                        return;
                    };
                    let view = ui.global::<View>();
                    if view.get_page() == 4 && !view.get_busy() && view.get_dialog().is_empty() {
                        dialog(
                            ui,
                            "build",
                            dir,
                            &format!(
                                "Buildx will send this folder to the builder for {} and load the image into that engine. Choose a trusted Dockerfile. An existing tag may be replaced.",
                                view.get_context()
                            ),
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
                    crate::desktop::provider()
                        .choose_output_file("Export to a new .tar archive", &filename)
                },
                move |ui, path| {
                    let view = ui.global::<View>();
                    if let Some(path) = path
                        && view.get_page() == 3
                        && !view.get_busy()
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
        "tag" => dialog(
            ui,
            action,
            key,
            &format!("Tag {key}. An existing tag will be reassigned to this image."),
            "Tag",
        ),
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
            if v.get_loading() || !v.get_error().is_empty() {
                notice(ui, "Refresh the resource list before deleting.", true);
                return;
            }
            let d = state.borrow();
            let mut ids = d.ids(key);
            let mut seen = HashSet::new();
            ids.retain(|id| seen.insert(id.clone()));
            if ids.is_empty() {
                return;
            }
            let skipped = if key.is_empty() {
                match page {
                    1 => exclude_used_images(&mut ids, &d.images),
                    3 => keep_removable_volumes(&mut ids, &d.volumes),
                    _ => 0,
                }
            } else {
                0
            };
            if ids.is_empty() {
                let message = if page == 3 {
                    "No selected volumes are eligible for bulk deletion."
                } else {
                    "All selected images are in use."
                };
                notice(ui, message, true);
                return;
            }
            if let Err(e) = preflight_delete(&d, page, &ids) {
                notice(ui, &e.to_string(), true);
                return;
            }
            v.set_deleting_selection(key.is_empty());
            if matches!(page, 1 | 3) {
                let mut prompt = if page == 3 {
                    "Deleting these volumes permanently removes all their data.".to_owned()
                } else {
                    "Docker will remove the following image references.".to_owned()
                };
                if skipped > 0 && page == 3 {
                    prompt.push_str(&format!(" Skipping {skipped} in use or unverified."));
                } else if skipped > 0 {
                    prompt.push_str(&format!(" Skipping {skipped} in use by containers."));
                } else if page == 1
                    && !key.is_empty()
                    && d.images
                        .iter()
                        .any(|i| i.containers > 0 && image_ref(i) == key)
                {
                    prompt.push_str(" This image is in use. Docker may still remove its tag.");
                }
                let target = ids.join("\n");
                dialog(
                    ui,
                    action,
                    &target,
                    &format!("{prompt}\n\n{target}"),
                    &format!("Delete ({})", ids.len()),
                );
                return;
            }
            if page == 4 {
                if ids.iter().any(|id| d.workspace.ambiguous.contains(id)) {
                    return notice(ui, "Cannot delete an ambiguous build ID.", true);
                }
                match build_targets(ids.iter().map(String::as_str), &d.builds) {
                    Ok(builds) => dialog(
                        ui,
                        action,
                        &ids.join("\n"),
                        &build_delete_prompt(&builds),
                        &format!("Delete ({})", builds.len()),
                    ),
                    Err(error) => notice(ui, &error.to_string(), true),
                }
            } else if page == 0 {
                let names = ids
                    .iter()
                    .map(|key| {
                        d.containers
                            .iter()
                            .find(|c| c.id == *key)
                            .map_or(key.as_str(), |c| c.name.as_str())
                    })
                    .collect::<Vec<_>>();
                let risk = "Stop containers before deleting them. Writable container layers will be lost. Volumes are kept.";
                dialog(
                    ui,
                    action,
                    &ids.join("\n"),
                    &format!("{risk}\n\n{}", names.join("\n")),
                    "Delete",
                );
            }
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
                for (done, (id, verb)) in jobs.iter().enumerate() {
                    docker::container_action(id, verb).with_context(|| {
                        format!(
                            "Updated {done} of {} containers. Failed to {verb} {}",
                            jobs.len(),
                            short(id)
                        )
                    })?;
                }
                Ok("Container state updated".to_owned())
            });
        }
        _ => {}
    }
}

fn keep_removable_volumes(ids: &mut Vec<String>, volumes: &[docker::Volume]) -> usize {
    let unused: HashSet<_> = volumes
        .iter()
        .filter(|v| v.batch_removable())
        .map(|v| v.name.as_str())
        .collect();
    let before = ids.len();
    ids.retain(|id| unused.contains(id.as_str()));
    before - ids.len()
}

fn check_volume_targets(
    target: &str,
    previous: &HashMap<String, docker::Volume>,
    current: &[docker::Volume],
) -> Result<()> {
    let after: HashMap<_, _> = current.iter().map(|v| (v.name.as_str(), v)).collect();
    for name in target.lines() {
        ensure!(
            previous
                .get(name)
                .zip(after.get(name))
                .is_some_and(|(old, new)| {
                    old.links == Some(0) && new.links == Some(0) && old.same_volume(new)
                }),
            "{name} changed or is now in use. No volumes were removed. Review the refreshed list."
        );
    }
    Ok(())
}

fn exclude_used_images(ids: &mut Vec<String>, images: &[docker::Image]) -> usize {
    let unused: HashSet<_> = images
        .iter()
        .filter(|i| i.containers == 0)
        .map(image_ref)
        .collect();
    let before = ids.len();
    ids.retain(|id| unused.contains(id));
    before - ids.len()
}

// A tag may be reassigned or a container created while the confirmation is open.
// Check the whole batch before the first removal and leave --force disabled.
fn check_image_targets<'a>(
    target: &str,
    previous: &'a [docker::Image],
    current: &[docker::Image],
) -> Result<HashMap<String, &'a docker::Image>> {
    let before: HashMap<_, _> = previous.iter().map(|i| (image_ref(i), i)).collect();
    let after: HashMap<_, _> = current.iter().map(|i| (image_ref(i), i)).collect();
    for key in target.lines() {
        let valid = before
            .get(key)
            .zip(after.get(key))
            .is_some_and(|(old, new)| {
                !old.id.is_empty()
                    && old.id == new.id
                    && (old.containers > 0 || new.containers == 0)
            });
        ensure!(
            valid,
            "{key} changed or is now in use. No images were removed. Review the refreshed list."
        );
    }
    Ok(before)
}

fn build_targets<'a, 'b>(
    ids: impl Iterator<Item = &'a str>,
    builds: &'b [docker::Build],
) -> Result<Vec<&'b docker::Build>> {
    let removable = docker::removable_builds(builds);
    ids.map(|reference| {
        removable.get(reference).copied().context(
            "Build history changed or the selection cannot be deleted. No records were removed. Review the refreshed list."
        )
    }).collect()
}

fn build_delete_prompt(builds: &[&docker::Build]) -> String {
    let mut prompt = String::from(
        "Delete these build history records and their logs? Built images will be kept.\n",
    );
    for build in builds {
        prompt.push('\n');
        if build.name != build.ref_id {
            prompt.push_str(&build.name.replace(['\n', '\r'], " "));
            prompt.push_str("  ·  ");
        }
        prompt.push_str(&build.ref_id);
    }
    prompt
}

fn preflight_delete(data: &crate::resources::Data, page: i32, ids: &[String]) -> Result<()> {
    // Reject the whole selection before deleting any eligible members.
    let selected: HashSet<_> = ids.iter().map(String::as_str).collect();
    if page == 0 {
        for c in data
            .containers
            .iter()
            .filter(|c| selected.contains(c.id.as_str()))
        {
            ensure!(
                !matches!(c.state.as_str(), "running" | "paused" | "restarting"),
                "Stop {} before deleting. No containers were removed.",
                c.name
            );
        }
    } else if page == 3 {
        for v in data
            .volumes
            .iter()
            .filter(|v| selected.contains(v.name.as_str()))
        {
            ensure!(
                v.links == Some(0),
                "{} is in use or its usage is unknown. No volumes were removed.",
                v.name
            );
        }
    }
    Ok(())
}

fn delete_batch(target: &str, mut remove: impl FnMut(&str) -> Result<String>) -> Result<String> {
    let total = target.lines().count();
    ensure!(total > 0, "No resources selected.");
    for (done, id) in target.lines().enumerate() {
        remove(id).with_context(|| {
            format!("Deleted {done} of {total}. Select the remaining resources again to retry. Failed to delete {id}")
        })?;
    }
    Ok("Deleted selected resources".into())
}

// All mutations, including disk cleanup, acquire this guard on the UI thread.
pub(crate) fn begin_mutation(ui: &AppWindow) -> bool {
    let view = ui.global::<View>();
    if view.get_busy() {
        return false;
    }
    view.set_busy(true);
    true
}

fn run(
    ui: &AppWindow,
    state: &State,
    kind: &str,
    job: impl FnOnce() -> Result<String> + Send + 'static,
) {
    if !begin_mutation(ui) {
        return;
    }
    let v = ui.global::<View>();
    let state = state.clone();
    let kind = kind.to_string();
    let page = v.get_page();
    let target = v.get_target();
    if !kind.is_empty() {
        v.set_reason("".into());
    }
    work(ui, job, move |ui, result| {
        let v = ui.global::<View>();
        v.set_busy(false);
        let owns_dialog = !kind.is_empty()
            && v.get_page() == page
            && v.get_dialog() == kind.as_str()
            && v.get_target() == target;
        // A batch may already have changed the engine even if a later step failed.
        // Discard its confirmation and require a fresh selection after refreshing.
        if owns_dialog && (result.is_ok() || kind == "delete") {
            v.set_dialog("".into());
            v.set_target("".into());
            v.set_env("".into());
            if kind == "delete" {
                let mut data = state.borrow_mut();
                if v.get_deleting_selection() {
                    data.selected.clear();
                } else {
                    for id in target.lines() {
                        data.selected.remove(id);
                    }
                }
                data.render(ui);
                drop(data);
                if result.is_ok() && target.lines().any(|id| v.get_detail_key() == id) {
                    close_detail(ui);
                    if v.get_page() == 4 {
                        crate::builds::back(ui, &state);
                    }
                }
            }
        }
        match result {
            Ok(message) => {
                if owns_dialog && kind == "run" {
                    navigate(ui, &state, 0)
                } else {
                    refresh(ui, &state, true)
                }
                notice(ui, &message, false);
            }
            Err(e) => {
                if owns_dialog && kind != "delete" {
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
    if v.get_busy() && v.get_dialog() != "settings" {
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
        "delete" if page == 1 => {
            let previous = {
                let keys: HashSet<_> = target.lines().collect();
                state
                    .borrow()
                    .images
                    .iter()
                    .filter(|image| keys.contains(image_ref(image).as_str()))
                    .cloned()
                    .collect::<Vec<_>>()
            };
            run(ui, state, &kind, move || {
                let checked = check_image_targets(&target, &previous, &docker::images()?)?;
                delete_batch(&target, |key| {
                    // Another client can move a tag while earlier commands run.
                    let expected = &checked[key].id;
                    if checked.len() > 1 && key != expected && !key.contains('@') {
                        let actual = docker::inspect("image", key)?;
                        ensure!(
                            actual["Id"].as_str() == Some(expected.as_str()),
                            "The tag now points to a different image."
                        );
                    }
                    docker::remove_image(key)
                })
            })
        }
        "delete" if page == 3 => {
            let previous = {
                let keys: HashSet<_> = target.lines().collect();
                state
                    .borrow()
                    .volumes
                    .iter()
                    .filter(|v| keys.contains(v.name.as_str()))
                    .map(|v| (v.name.clone(), v.clone()))
                    .collect()
            };
            run(ui, state, &kind, move || {
                check_volume_targets(&target, &previous, &docker::volumes()?)?;
                delete_batch(&target, |name| {
                    docker::remove_checked_volume(&previous[name])
                })
            })
        }
        "delete"
            if page == 4
                && target
                    .lines()
                    .any(|id| state.borrow().workspace.ambiguous.contains(id)) =>
        {
            v.set_reason(
                "Another builder node has the same build ID. Cannot delete this record.".into(),
            );
        }
        "delete" if page == 4 => run(ui, state, &kind, move || {
            // Recheck the whole batch before deleting the first history record.
            build_targets(target.lines(), &docker::builds()?)?;
            delete_batch(&target, docker::remove_build)
        }),
        "delete" if page == 0 => run(ui, state, &kind, move || {
            delete_batch(&target, |id| docker::container_action(id, "delete"))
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
                let (id, warning) = docker::run_image_with_warning(&config)?;
                let mut message = format!("Started container {}", short(&id));
                if let Some(warning) = warning {
                    message.push_str(". ");
                    message.push_str(warning);
                }
                Ok(message)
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
    fn build_history_checks_full_refs_and_rejects_active_or_ambiguous_records() {
        let build = |reference: &str, status: &str| docker::Build {
            ref_id: reference.into(),
            name: "same-target".into(),
            status: status.into(),
            ..Default::default()
        };
        let mut history = vec![
            build("local/one/a", "Completed"),
            build("local/two/b", "Error"),
        ];
        let target = "local/two/b\nlocal/one/a";
        let selected = build_targets(target.lines(), &history).unwrap();
        let prompt = build_delete_prompt(&selected);
        assert!(prompt.ends_with("same-target  ·  local/two/b\nsame-target  ·  local/one/a"));
        assert!(build_targets(target.lines(), &history[1..]).is_err());
        history[0].ref_id = "local/other/a".into();
        assert!(build_targets(target.lines(), &history).is_err());
        for status in ["Running", "unknown", ""] {
            history[0] = build("local/one/a", status);
            assert!(build_targets(target.lines(), &history).is_err());
        }
        history[0] = build("local/one/a", "Failed");
        history.push(build("local/other/a", "Running"));
        assert!(build_targets(target.lines(), &history).is_err());
        assert!(build_targets(["local/two/b"].into_iter(), &history).is_ok());
        for invalid in ["", "local/one/--all", "one/a\nlocal/two/b"] {
            let malformed = [build(invalid, "Completed")];
            assert!(build_targets([invalid].into_iter(), &malformed).is_err());
        }
    }

    #[test]
    fn volume_batch_skips_used_and_rejects_changes_before_removal() {
        let volume = |name: &str, links| docker::Volume {
            name: name.into(),
            links: Some(links),
            created: "original".into(),
            ..Default::default()
        };
        let mut current = [volume("cache", 0), volume("db", 2), volume("logs", 0)];
        let previous = current
            .iter()
            .map(|v| (v.name.clone(), v.clone()))
            .collect();
        let mut keys = current.iter().map(|v| v.name.clone()).collect();
        assert_eq!(keep_removable_volumes(&mut keys, &current), 1);
        assert_eq!(keys, ["cache", "logs"]);
        let targets = keys.join("\n");
        assert!(check_volume_targets(&targets, &previous, &current).is_ok());
        assert!(check_volume_targets(&targets, &previous, &current[..2]).is_err());
        current[2].links = None;
        assert!(check_volume_targets(&targets, &previous, &current).is_err());
        current[2].links = Some(1);
        assert!(check_volume_targets(&targets, &previous, &current).is_err());
        current[2].links = Some(0);
        current[2].created = "replacement".into();
        assert!(check_volume_targets(&targets, &previous, &current).is_err());
        current[1].links = Some(0);
        assert!(check_volume_targets("db", &previous, &current).is_err());
        current[1].created.clear();
        current[2].links = None;
        let mut keys = vec!["cache".into(), "db".into(), "logs".into()];
        assert_eq!(keep_removable_volumes(&mut keys, &current), 2);
        assert_eq!(keys, ["cache"]);
    }

    #[test]
    fn image_batch_skips_used_and_rejects_changed_targets_before_removal() {
        let image = |tag: &str, containers| docker::Image {
            repository: "app".into(),
            tag: tag.into(),
            id: format!("original-{tag}"),
            containers,
            ..Default::default()
        };
        let original = [image("old", 0), image("busy", 2), image("spare", 0)];
        let mut keys: Vec<_> = original.iter().map(image_ref).collect();
        assert_eq!(exclude_used_images(&mut keys, &original), 1);
        assert_eq!(keys, ["app:old", "app:spare"]);
        let targets = keys.join("\n");
        assert!(check_image_targets(&targets, &original, &original).is_ok());
        assert!(check_image_targets(&targets, &original, &original[..2]).is_err());
        let mut updated = original.clone();
        updated[2].containers = 1;
        assert!(check_image_targets(&targets, &original, &updated).is_err());
        updated[2].containers = 0;
        updated[2].id = "replacement".into();
        assert!(check_image_targets(&targets, &original, &updated).is_err());
        let mut busy = vec!["app:busy".into()];
        assert_eq!(exclude_used_images(&mut busy, &original), 1);
        assert!(busy.is_empty());
    }

    #[test]
    fn preflight_rejects_mixed_live_and_stopped_containers() {
        let mut data = crate::resources::Data::default();
        data.containers.push(docker::Container {
            id: "stopped".into(),
            state: "exited".into(),
            ..Default::default()
        });
        data.containers.push(docker::Container {
            id: "app".into(),
            name: "app".into(),
            ..Default::default()
        });
        let ids = ["stopped".into(), "app".into()];
        for state in ["running", "paused", "restarting"] {
            data.containers[1].state = state.into();
            assert!(preflight_delete(&data, 0, &ids).is_err());
            assert!(preflight_delete(&data, 0, &ids[..1]).is_ok());
        }
        data.volumes.push(docker::Volume {
            name: "app".into(),
            links: Some(1),
            ..Default::default()
        });
        assert!(preflight_delete(&data, 3, &ids).is_err());
    }

    #[test]
    fn deletion_stops_at_failure_and_reports_progress_and_target() {
        let mut attempted = vec![];
        let error = delete_batch("first\nfailed\nlast", |id| {
            attempted.push(id.to_owned());
            ensure!(id != "failed", "volume in use");
            Ok(String::new())
        })
        .unwrap_err();
        assert_eq!(attempted, ["first", "failed"]);
        let message = format!("{error:#}");
        assert!(message.contains("Deleted 1 of 3"));
        assert!(message.contains("failed: volume in use"));
        assert!(delete_batch("", |_| panic!("unexpected Docker call")).is_err());
        assert!(delete_batch("remaining", |_| Ok(String::new())).is_ok());
    }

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
