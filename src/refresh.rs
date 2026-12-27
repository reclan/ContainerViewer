//! Coordinate background Docker reads and publish results on the UI thread.
use crate::{
    AppWindow, State, View, builds, details, disk, docker, logs, operations,
    resources::{self, Data},
    stats, telemetry, work,
};
use slint::{ComponentHandle, Model};

fn measure(ui: &AppWindow, state: &State) {
    if ui.global::<View>().get_page() != 0 || state.borrow().measuring {
        return;
    }
    state.borrow_mut().measuring = true;
    let state = state.clone();
    let revision = stats::revision();
    work(ui, docker::stats, move |ui, result| {
        let mut data = state.borrow_mut();
        data.measuring = false;
        if ui.global::<View>().get_page() != 0 {
            return;
        }
        if revision != stats::revision() {
            // The inventory changed while a sample from an older poll was pending.
            drop(data);
            measure(ui, &state);
            return;
        }
        match result {
            Ok(items) => {
                data.stats_error.clear();
                data.stats = items.into_iter().map(|s| (s.id.clone(), s)).collect();
                data.metrics(ui, true);
            }
            Err(e) => {
                data.stats_error = e.to_string();
                data.stats.clear();
                ui.global::<View>().set_metrics(Default::default());
            }
        }
        data.refresh_stats(ui);
        stats::record(ui, &data.stats);
        let view = ui.global::<View>();
        if view.get_tab() == "Stats" {
            view.set_body(data.stats_error.as_str().into());
        }
    });
}

enum PageData {
    Containers(Vec<docker::Container>),
    Images(Vec<docker::Image>),
    Volumes(Vec<docker::Volume>),
    Builds(Vec<docker::Build>),
    Disk,
}

#[derive(Debug, PartialEq)]
enum InspectorChange {
    Keep,
    Reload,
    Close,
}

impl PageData {
    // Use the complete result, since filters and folded groups can hide a
    // resource that is still open in the inspector.
    fn inspector_change(&self, previous: &Data, key: &str, force: bool) -> InspectorChange {
        use InspectorChange::*;
        if key.is_empty() {
            return Keep;
        }
        let changed = match self {
            Self::Containers(items) => {
                let Some(item) = items.iter().find(|c| c.id == key) else {
                    return Close;
                };
                previous
                    .containers
                    .iter()
                    .find(|c| c.id == key)
                    .is_none_or(|old| {
                        old.state != item.state
                            || old.started != item.started
                            || old.health != item.health
                            || old.name != item.name
                    })
            }
            Self::Images(items) => {
                let Some(item) = items.iter().find(|i| resources::image_ref(i) == key) else {
                    return Close;
                };
                previous
                    .images
                    .iter()
                    .find(|i| resources::image_ref(i) == key)
                    != Some(item)
            }
            Self::Volumes(items) => {
                let Some(item) = items.iter().find(|v| v.name == key) else {
                    return Close;
                };
                previous.volumes.iter().find(|v| v.name == key) != Some(item)
            }
            Self::Builds(items) => {
                let Some(item) = items.iter().find(|b| b.ref_id == key) else {
                    return if previous.workspace.archived(key).is_some() {
                        Keep
                    } else {
                        Close
                    };
                };
                previous.builds.iter().find(|b| b.ref_id == key) != Some(item)
            }
            Self::Disk => return Keep,
        };
        if force || changed { Reload } else { Keep }
    }
}

fn engine_capacity(cpus: usize, memory: u64) -> String {
    let mut text = match cpus {
        0 => String::new(),
        1 => "1 CPU".to_owned(),
        n => format!("{n} CPUs"),
    };
    if memory > 0 {
        if !text.is_empty() {
            text.push_str(" · ");
        }
        text.push_str(&resources::bytes(memory));
    }
    text
}

pub(crate) fn engine_status(view: &View<'_>, info: &docker::Info) {
    view.set_context(info.context.as_str().into());
    if info.version.is_empty() {
        view.set_engine("Docker".into());
        view.set_version("".into());
    } else {
        view.set_engine(format!("Docker {}", info.version).into());
        view.set_version(format!("v{}", info.version).into());
    }
    view.set_engine_host(info.name.as_str().into());
    view.set_engine_platform(match (info.os.as_str(), info.arch.as_str()) {
        ("", arch) => arch.into(),
        (os, "") => os.into(),
        (os, arch) => format!("{os} · {arch}").into(),
    });
    view.set_engine_capacity(engine_capacity(info.cpus, info.memory).into());
    view.set_runtime(if info.cgroup_version.is_empty() {
        info.driver.as_str().into()
    } else {
        format!("{} · cgroup{}", info.driver, info.cgroup_version).into()
    });
    view.set_container_count(
        (info.running + info.paused + info.stopped)
            .to_string()
            .into(),
    );
    view.set_image_count(info.images.to_string().into());
    view.set_volume_count(
        info.volume_count
            .map(|n| n.to_string())
            .unwrap_or_default()
            .into(),
    );
    view.set_storage_root(info.storage_root.as_str().into());
    view.set_endpoint(info.endpoint.as_str().into());
}

pub(crate) fn host_usage(view: &View<'_>, host: Option<telemetry::Host>) {
    let cpu = host.and_then(|h| h.cpu);
    view.set_cpu_load(cpu.unwrap_or_default() as f32 / 100.0);
    view.set_host_cpu(cpu.map(|n| format!("{n:.1}%")).unwrap_or_default().into());
    let (amount, ratio) = host
        .map(|h| {
            let gib = (1u64 << 30) as f64;
            let (used, total) = (h.memory_used as f64 / gib, h.memory_total as f64 / gib);
            (format!("{used:.1} / {total:.1}G"), (used / total) as f32)
        })
        .unwrap_or_default();
    view.set_mem_load(ratio);
    view.set_host_mem(amount.into());
}

// Reading disk usage and Buildx can take considerably longer than listing
// containers. Populate their badges separately without delaying the first frame.
pub(crate) fn sidebar_counts(ui: &AppWindow) {
    work(
        ui,
        || docker::builds().map(|v| v.len()),
        |win, count| {
            let view = win.global::<View>();
            if view.get_build_count().is_empty()
                && let Ok(n) = count
            {
                view.set_build_count(n.to_string().into());
            }
        },
    );
    work(ui, docker::disk_reclaimable, |win, size| {
        if let Ok(size) = size {
            win.global::<View>().set_disk_badge(disk::badge(size));
        }
    });
}

// A slow system df must not block the next inventory poll. Only an explicit
// refresh or a changed inventory invalidates a size report already in flight.
#[derive(Default, Debug, PartialEq)]
pub(crate) enum VolumeScan {
    #[default]
    Idle,
    Running,
    Discard,
    Repeat,
}

impl VolumeScan {
    fn invalidate(&mut self) {
        if *self != Self::Idle {
            *self = Self::Discard;
        }
    }

    fn request(&mut self) -> bool {
        match self {
            Self::Idle => {
                *self = Self::Running;
                true
            }
            Self::Running => false,
            Self::Discard | Self::Repeat => {
                *self = Self::Repeat;
                false
            }
        }
    }
}

fn scan_volumes(ui: &AppWindow, state: &State) {
    let mut data = state.borrow_mut();
    if data.volumes.is_empty() || !data.volume_scan.request() {
        return;
    }
    let state = state.clone();
    work(ui, docker::volume_usage, move |ui, result| {
        let view = ui.global::<View>();
        let mut data = state.borrow_mut();
        let completed = std::mem::take(&mut data.volume_scan);
        if view.get_page() != 3 {
            return;
        }
        match completed {
            VolumeScan::Running => {}
            VolumeScan::Repeat => {
                drop(data);
                scan_volumes(ui, &state);
                return;
            }
            VolumeScan::Discard | VolumeScan::Idle => return,
        }
        let mut updated = data.volumes.clone();
        result.unwrap_or_default().apply(&mut updated);
        if updated != data.volumes {
            data.replace_volumes(updated);
            data.render(ui);
            if view.get_tab() == "Overview" {
                details::open(ui, "Overview", &data.volumes);
            }
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refresh {
    Periodic,
    Navigate,
    Reload,
}

// The engine summary is shared across pages. A slow info call must neither
// hold up a table nor compete with more info calls during fast navigation.
fn refresh_engine(ui: &AppWindow, state: &State, reason: Refresh) {
    if !state.borrow_mut().request_engine(reason) {
        return;
    }
    let revision = state.borrow().request;
    let state = state.clone();
    work(
        ui,
        || {
            let info = docker::info();
            let host = info.as_ref().ok().and_then(telemetry::sample);
            (info, host)
        },
        move |ui, (engine, host)| {
            let view = ui.global::<View>();
            let mut data = state.borrow_mut();
            if data.engine_request.take() != Some(revision) {
                drop(data);
                refresh_engine(ui, &state, Refresh::Periodic);
                return;
            }
            host_usage(&view, host);
            match engine {
                Ok(mut info) => {
                    let links_changed = docker::local_endpoint(&data.engine.endpoint)
                        != docker::local_endpoint(&info.endpoint);
                    let capacity_changed =
                        (data.engine.cpus, data.engine.memory) != (info.cpus, info.memory);
                    if view.get_page() == 3
                        && !view.get_loading()
                        && view.get_inventory_error().is_empty()
                    {
                        // The current table is more precise than the cached sidebar count.
                        info.volume_count = Some(data.volumes.len());
                    }
                    view.set_online(1);
                    view.set_engine_error("".into());
                    engine_status(&view, &info);
                    if !matches!(view.get_page(), 0 | 2) {
                        view.set_summary(
                            format!(
                                "{} containers ({} running)",
                                info.running + info.paused + info.stopped,
                                info.running
                            )
                            .into(),
                        );
                    }
                    data.engine = info;
                    if capacity_changed && view.get_metrics().row_count() > 0 {
                        data.metrics(ui, false);
                    }
                    if links_changed && view.get_page() == 0 && !data.containers.is_empty() {
                        data.render(ui);
                    }
                }
                Err(e) => {
                    view.set_online(0);
                    view.set_engine_error(e.to_string().into());
                    view.set_engine("Unavailable".into());
                    view.set_runtime("Offline".into());
                    view.set_version("".into());
                }
            }
        },
    );
}

// Only preview a cold table. On refresh keep the existing, verified rows and
// selection until the new inventory is complete. Deletion stays gated by loading.
fn volume_preview(
    ui: &AppWindow,
    state: &State,
    revision: u64,
) -> async_channel::Sender<Vec<docker::Volume>> {
    let (sender, receiver) = async_channel::bounded(1);
    let weak = ui.as_weak();
    let generation = ui.global::<View>().get_generation();
    let state = state.clone();
    slint::spawn_local(async move {
        let Ok(volumes) = receiver.recv().await else {
            return;
        };
        let Some(ui) = weak.upgrade() else { return };
        let view = ui.global::<View>();
        let mut data = state.borrow_mut();
        if generation == view.get_generation()
            && data.request == revision
            && view.get_page() == 3
            && view.get_loading()
        {
            data.volumes = volumes;
            data.volume_preview = true;
            data.render(&ui);
        }
    })
    .expect("Slint event loop is unavailable");
    sender
}

pub(crate) fn refresh(ui: &AppWindow, state: &State, reason: Refresh) {
    let force = reason != Refresh::Periodic;
    let view = ui.global::<View>();
    if view.get_loading() && !force {
        return;
    }
    let page = view.get_page();
    if page == 5 {
        disk::refresh(ui);
    }
    let (revision, read) = {
        let mut data = state.borrow_mut();
        if force {
            data.volume_scan.invalidate();
        }
        // A forced refresh can supersede a preview before its owner scan ends.
        data.volume_preview = false;
        data.request += 1;
        (data.request, data.inventory_read.replace())
    };
    refresh_engine(ui, state, reason);
    let state = state.clone();
    view.set_loading(true);
    let preview = (page == 3 && state.borrow().volumes.is_empty())
        .then(|| volume_preview(ui, &state, revision));
    work(
        ui,
        move || {
            read.run(|| match page {
                0 | 2 => docker::containers().map(PageData::Containers),
                1 => docker::images().map(PageData::Images),
                3 => match preview {
                    Some(sender) => docker::volume_inventory_with_preview(move |volumes| {
                        let _ = sender.try_send(volumes.to_vec());
                    }),
                    None => docker::volume_inventory(),
                }
                .map(PageData::Volumes),
                4 => docker::builds().map(PageData::Builds),
                _ => Ok(PageData::Disk),
            })
        },
        move |ui, result| {
            let view = ui.global::<View>();
            let mut data = state.borrow_mut();
            if data.request != revision || page != view.get_page() {
                return;
            }
            view.set_loading(false);
            let mut error = String::new();
            let previous_lifetimes = stats::revision();
            let refresh_builds = page == 4 && result.is_ok();
            let mut render = !refresh_builds;
            let refresh_sizes = page == 3 && result.is_ok();
            match result {
                Ok(mut items) => {
                    if let PageData::Volumes(volumes) = &mut items {
                        data.keep_volume_sizes(volumes);
                    }
                    view.set_last_sync(chrono::Local::now().format("%H:%M:%S").to_string().into());
                    let key = view.get_detail_key();
                    let change = items.inspector_change(&data, &key, force);
                    if change == InspectorChange::Close {
                        operations::close_detail(ui);
                    }
                    match items {
                        PageData::Containers(v) => {
                            if let Some(c) = v.iter().find(|c| c.id == key.as_str()) {
                                view.set_detail(c.name.as_str().into());
                            }
                            if !force && page == 0 && v == data.containers {
                                render = false;
                            }
                            stats::started(&v, &mut data.stats);
                            data.containers = v;
                            if page == 2 || view.get_tab() == "Logs" {
                                logs::refresh(
                                    ui,
                                    &data.containers,
                                    view.get_detail_key().as_str(),
                                    reason,
                                );
                            }
                        }
                        PageData::Images(v) => {
                            if let Some(i) =
                                v.iter().find(|i| resources::image_ref(i) == key.as_str())
                            {
                                view.set_detail_id(resources::short(&i.id).into());
                            }
                            data.replace_images(v);
                        }
                        PageData::Volumes(v) => {
                            view.set_volume_count(v.len().to_string().into());
                            if v != data.volumes {
                                data.volume_scan.invalidate();
                            } else if !force && !data.volume_preview {
                                render = false;
                            }
                            data.replace_volumes(v);
                        }
                        PageData::Builds(v) => {
                            view.set_build_count(v.len().to_string().into());
                            data.builds = v;
                        }
                        PageData::Disk => {}
                    }
                    let tab = view.get_tab();
                    if change == InspectorChange::Reload
                        && matches!(
                            tab.as_str(),
                            "Overview" | "Inspect" | "Mounts" | "Layers" | "Containers"
                        )
                    {
                        details::open(ui, &tab, &data.volumes);
                    }
                }
                Err(e) => {
                    error = e.to_string();
                }
            }
            view.set_inventory_error(error.into());
            if render {
                data.render(ui);
            }
            if stats::revision() != previous_lifetimes && page == 0 && view.get_tab() == "Stats" {
                stats::select(ui);
            }
            let initial = if page == 0
                && !data.initial_inspector_shown
                && view.get_inventory_error().is_empty()
            {
                data.initial_inspector_shown = true;
                if view.get_build_count().is_empty() {
                    sidebar_counts(ui);
                }
                view.get_rows().iter().find(|r| r.running && !r.group)
            } else {
                None
            };
            drop(data);
            if refresh_sizes {
                scan_volumes(ui, &state);
            }
            if refresh_builds {
                builds::inventory(ui, &state, force);
            }
            // The Containers page is the only consumer of docker stats.
            // Establish container lifetimes before starting a sample.
            if page == 0 {
                measure(ui, &state);
            }
            if let Some(first) = initial {
                operations::handle(ui, &state, "Logs", first.key.as_str());
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_capacity_omits_unknown_values() {
        assert_eq!(engine_capacity(0, 0), "");
        assert_eq!(engine_capacity(0, 16_000_000_000), "16.0 GB");
        assert_eq!(engine_capacity(1, 0), "1 CPU");
        assert_eq!(engine_capacity(48, 67_400_000_000), "48 CPUs · 67.4 GB");
    }

    #[test]
    fn volume_scans_coalesce_without_starving_slow_reports() {
        let mut scan = VolumeScan::default();
        assert!(scan.request());
        assert!(!scan.request());
        assert_eq!(scan, VolumeScan::Running);
        scan.invalidate();
        assert_eq!(scan, VolumeScan::Discard);
        assert!(!scan.request());
        assert!(!scan.request());
        assert_eq!(std::mem::take(&mut scan), VolumeScan::Repeat);
        assert!(scan.request());
        scan.invalidate();
        assert!(!scan.request());
        scan.invalidate();
        assert_eq!(std::mem::take(&mut scan), VolumeScan::Discard);
        assert!(scan.request());
    }

    #[test]
    fn inspector_tracks_lifecycle_even_when_row_is_filtered_out() {
        let container = docker::Container {
            id: "one".into(),
            state: "running".into(),
            ..Default::default()
        };
        let previous = Data {
            containers: vec![container.clone()],
            ..Default::default()
        };
        let mut current = container;
        current.status = "Up 2 minutes".into();
        let unchanged = PageData::Containers(vec![current.clone()]);
        assert_eq!(
            unchanged.inspector_change(&previous, "one", false),
            InspectorChange::Keep
        );
        assert_eq!(
            unchanged.inspector_change(&previous, "one", true),
            InspectorChange::Reload
        );
        current.state = "exited".into();
        let stopped = PageData::Containers(vec![current]);
        assert_eq!(
            stopped.inspector_change(&previous, "one", false),
            InspectorChange::Reload
        );
        let deleted = PageData::Containers(vec![]);
        assert_eq!(
            deleted.inspector_change(&previous, "one", true),
            InspectorChange::Close
        );
        assert_eq!(
            deleted.inspector_change(&previous, "", true),
            InspectorChange::Keep
        );
    }
}
