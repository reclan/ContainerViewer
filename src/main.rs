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
mod refresh;
mod renderer;
mod resources;
mod stats;
mod telemetry;
mod volume_tools;
mod zoom;
use refresh::{Refresh, refresh};
use resources::{Data, page_config};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Timer, TimerMode};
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
}
