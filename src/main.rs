#![recursion_limit = "512"]
#![cfg_attr(windows, windows_subsystem = "windows")]
slint::include_modules!();
pub use container_viewer::docker;
mod build_info;
mod builds;
mod contexts;
mod desktop;
mod details;
mod disk;
mod logs;
mod operations;
mod renderer;
mod resources;
mod stats;
mod telemetry;
mod volume_tools;
mod zoom;
use resources::{Data, page_config};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Model, Timer, TimerMode};
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

type State = Rc<RefCell<Data>>;

#[derive(Serialize, Deserialize)]
struct Settings {
    dark: bool,
    grouped: bool,
    compact: bool,
    interval: i32,
    #[serde(default = "zoom::default_percent")]
    ui_zoom: i32,
}
fn prefs_path() -> Option<PathBuf> {
    let dir = desktop::provider().config_dir()?;
    Some(dir.join("container-viewer/settings.json"))
}
fn persist(ui: &AppWindow) {
    let view = ui.global::<View>();
    let p = Settings {
        dark: ui.global::<Theme>().get_dark(),
        grouped: view.get_grouped(),
        compact: view.get_compact(),
        interval: view.get_interval(),
        ui_zoom: view.get_zoom(),
    };
    if let Some(path) = prefs_path() {
        let result = std::fs::create_dir_all(path.parent().unwrap())
            .and_then(|_| std::fs::write(path, serde_json::to_vec_pretty(&p)?));
        if let Err(e) = result {
            notice(ui, &format!("Could not save settings: {e}"), true);
        }
    }
}

fn notice(ui: &AppWindow, text: &str, fail: bool) {
    let view = ui.global::<View>();
    view.set_fail(fail);
    let text = text.chars().take(450).collect::<String>();
    view.set_notice(text.as_str().into());
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_secs(if fail { 9 } else { 3 }), move || {
        if let Some(ui) = weak.upgrade() {
            let v = ui.global::<View>();
            if v.get_notice() == text.as_str() {
                v.set_notice("".into());
            }
        }
    });
}

// Blocking Docker calls run in the worker pool. Only the UI thread accesses Slint and Data.
fn work<R: Send + 'static>(
    ui: &AppWindow,
    task: impl FnOnce() -> R + Send + 'static,
    then: impl FnOnce(&AppWindow, R) + 'static,
) {
    let weak = ui.as_weak();
    let generation = ui.global::<View>().get_generation();
    let session = docker::snapshot();
    slint::spawn_local(async move {
        let result = blocking::unblock(move || session.run(task)).await;
        if let Some(ui) = weak.upgrade()
            && ui.global::<View>().get_generation() == generation
        {
            then(&ui, result);
        }
    })
    .expect("Slint event loop is unavailable");
}

fn measure(ui: &AppWindow, state: &State) {
    if state.borrow().measuring {
        return;
    }
    state.borrow_mut().measuring = true;
    let state = state.clone();
    let revision = stats::revision();
    work(ui, docker::stats, move |ui, result| {
        let mut data = state.borrow_mut();
        data.measuring = false;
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
        if ui.global::<View>().get_page() == 0 {
            data.render(ui);
        }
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

fn engine_status(view: &View<'_>, info: &docker::Info) {
    view.set_context(info.context.as_str().into());
    view.set_engine(format!("Docker {}", info.version).into());
    view.set_runtime(if info.cgroup_version.is_empty() {
        info.driver.as_str().into()
    } else {
        format!("{} · cgroup{}", info.driver, info.cgroup_version).into()
    });
    view.set_version(format!("v{}", info.version).into());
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

fn host_usage(view: &View<'_>, host: Option<telemetry::Host>) {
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
fn sidebar_counts(ui: &AppWindow) {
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

// system df can take minutes on large engines. Keep one scan in flight
// per context and discard its result if the inventory has been replaced.
fn scan_volumes(ui: &AppWindow, state: &State) {
    let mut data = state.borrow_mut();
    // A refresh during an existing scan queues only the most recent
    // successfully loaded inventory. Failed loads never request a scan.
    let revision = data.request;
    if data.volumes.is_empty() || data.volume_scan.replace(revision).is_some() {
        return;
    }
    let state = state.clone();
    work(ui, docker::volume_usage, move |ui, result| {
        let view = ui.global::<View>();
        let mut data = state.borrow_mut();
        let requested = data.volume_scan.take();
        if view.get_page() != 3 || requested != Some(data.request) {
            return;
        }
        if revision != data.request {
            drop(data);
            scan_volumes(ui, &state);
            return;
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
enum Refresh {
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

fn refresh(ui: &AppWindow, state: &State, reason: Refresh) {
    let force = reason != Refresh::Periodic;
    let view = ui.global::<View>();
    if view.get_loading() && !force {
        return;
    }
    let page = view.get_page();
    if page == 5 {
        disk::refresh(ui);
    }
    if page == 3 && !force && state.borrow().volume_scan.is_some() {
        measure(ui, state);
        return;
    }
    let revision = {
        let mut data = state.borrow_mut();
        // A forced refresh can supersede a preview before its owner scan ends.
        data.volume_preview = false;
        data.request += 1;
        data.request
    };
    refresh_engine(ui, state, reason);
    let state = state.clone();
    view.set_loading(true);
    let preview = (page == 3 && state.borrow().volumes.is_empty())
        .then(|| volume_preview(ui, &state, revision));
    work(
        ui,
        move || match page {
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
                            stats::started(&v, &mut data.stats);
                            data.containers = v;
                            if page == 2 || view.get_tab() == "Logs" {
                                logs::refresh(ui, &data.containers, view.get_detail_key().as_str());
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
            if !refresh_builds {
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
            // Give the list priority over docker stats. For container pages
            // this also establishes lifetimes before requesting their sample.
            measure(ui, &state);
            if let Some(first) = initial {
                operations::handle(ui, &state, "Logs", first.key.as_str());
            }
        },
    );
}

fn navigate(ui: &AppWindow, state: &State, page: i32) {
    set_page(ui, state, page);
    refresh(ui, state, Refresh::Navigate);
}

fn set_page(ui: &AppWindow, state: &State, page: i32) {
    let view = ui.global::<View>();
    ui.global::<DiskState>().set_stage(0);
    operations::close_detail(ui);
    if view.get_page() == 4 {
        state.borrow_mut().workspace.leave(ui);
    }
    if state.borrow().volume_preview {
        let mut data = state.borrow_mut();
        data.volumes.clear();
        data.volume_preview = false;
    }
    view.set_inventory_error("".into());
    view.set_query("".into());
    view.set_filter(0);
    view.set_sort_column(-1);
    view.set_page(page);
    page_config(&view);
    state.borrow_mut().selected.clear();
    state.borrow_mut().render(ui);
}

fn main() -> anyhow::Result<()> {
    renderer::select()?;
    let ui = AppWindow::new()?;
    desktop::provider().register()?;
    ui.global::<View>()
        .set_native_window_controls(desktop::provider().native_window_controls());
    if container_viewer::platform::storage::provider()
        .cleanup_env()
        .is_err()
    {
        notice(
            &ui,
            "Could not clean up temporary Docker environment files.",
            true,
        );
    }
    let view = ui.global::<View>();
    let mut saved_zoom = zoom::default_percent();
    if let Some(p) = prefs_path()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
    {
        saved_zoom = p.ui_zoom;
        ui.global::<Theme>().set_dark(p.dark);
        view.set_compact(p.compact);
        view.set_grouped(p.grouped);
        if matches!(p.interval, 0 | 2 | 5 | 10 | 30) {
            view.set_interval(p.interval);
        }
    }
    let state = State::default();
    disk::init(&ui, &state);
    logs::init(&ui);
    let _build_timer = builds::init(&ui, &state);
    // A disconnected daemon may never return ClientInfo. The local CLI can
    // still identify the selected context, so the picker works while offline.
    work(&ui, docker::context_name, |win, result| {
        if let Ok(name) = result {
            win.global::<View>().set_context(name.into());
        }
    });
    macro_rules! listen{
        ($handler:ident,|$ui:ident,$data:ident $(,$arg:ident)*| $body:expr) => {{
            let weak=ui.as_weak();
            let $data=state.clone();
            view.$handler(move |$($arg),*|{if let Some($ui)=weak.upgrade(){$body}});
        }}
    }
    listen!(on_list_contexts, |win, _data| contexts::list(&win));
    listen!(on_switch_context, |win, data, name| contexts::connect(
        &win,
        &data,
        name.to_string()
    ));
    listen!(on_navigate, |win, data, p| navigate(&win, &data, p));
    listen!(on_update, |win, data| data.borrow_mut().render(&win));
    listen!(on_refresh, |win, data| {
        let v = win.global::<View>();
        if !v.get_loading() {
            refresh(&win, &data, Refresh::Reload);
        }
    });
    listen!(on_submit, |win, data| operations::submit(&win, &data));
    listen!(on_sort, |win, data, col| {
        let v = win.global::<View>();
        v.set_desc(v.get_sort_column() == col && !v.get_desc());
        v.set_sort_column(col);
        data.borrow_mut().render(&win);
    });
    listen!(on_action, |win, data, action, key| operations::handle(
        &win, &data, &action, &key
    ));
    listen!(on_show_tab, |win, data, tab| operations::tab(
        &win, &data, &tab
    ));
    listen!(on_persist, |win, _data| persist(&win));
    let timer = Timer::default();
    let weak = ui.as_weak();
    let snapshot = state.clone();
    let mut tick = 0;
    timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(ui) = weak.upgrade() else { return };
        let view = ui.global::<View>();
        let interval = view.get_interval();
        if interval == 0 {
            tick = 0;
            return;
        }
        tick += 1;
        let slow = matches!(view.get_page(), 3 | 5);
        if interval > 0 && tick >= if slow { interval.max(30) } else { interval } {
            tick = 0;
            if view.get_dialog().is_empty() && !view.get_busy() {
                refresh(&ui, &snapshot, Refresh::Periodic);
            }
        }
    });
    ui.show()?;
    zoom::install(&ui, saved_zoom);
    navigate(&ui, &state, 0);
    slint::run_event_loop()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_settings_default_to_native_dpi() {
        let old = r#"{"dark":true,"grouped":true,"compact":false,"interval":5}"#;
        let mut prefs: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(prefs.ui_zoom, 100);
        prefs.ui_zoom = 125;
        let saved = serde_json::to_string(&prefs).unwrap();
        let prefs: Settings = serde_json::from_str(&saved).unwrap();
        assert_eq!(prefs.ui_zoom, 125);
        assert!(prefs.dark);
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
