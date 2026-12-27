//! Change the engine in this window only. A failed probe leaves the current UI intact.
use crate::{
    AppWindow, Data, DiskState, LogState, State, View, docker, navigate,
    refresh::{engine_status, host_usage, sidebar_counts},
    resources::model,
    stats, work,
};
use slint::{ComponentHandle, Model};

pub fn list(ui: &AppWindow) {
    let v = ui.global::<View>();
    if v.get_busy()
        || ui.global::<DiskState>().get_stage() != 0
        || !matches!(v.get_dialog().as_str(), "" | "contexts")
    {
        return;
    }
    v.set_dialog("contexts".into());
    if v.get_contexts_loading() {
        return;
    }
    v.set_contexts_loading(true);
    v.set_context_cursor(-1);
    v.set_context_error("".into());
    v.set_context_warning("".into());
    v.set_contexts(Default::default());
    work(ui, docker::discover_contexts, |win, result| {
        let v = win.global::<View>();
        v.set_contexts_loading(false);
        match result {
            Ok(list) if list.entries.is_empty() => {
                v.set_context_error("No Docker contexts found.".into())
            }
            Ok(list) => {
                v.set_context_warning(list.warning.unwrap_or_default().into());
                let items: Vec<_> = list
                    .entries
                    .into_iter()
                    .map(|(name, endpoint)| {
                        let label = if name.is_empty() {
                            docker::DIRECT_HOST_LABEL
                        } else {
                            &name
                        };
                        crate::ContextItem {
                            label: label.into(),
                            name: name.into(),
                            kind: match endpoint.split_once("://").map(|s| s.0) {
                                _ if docker::local_endpoint(&endpoint) => "(local)",
                                Some("ssh" | "tcp") => "(remote)",
                                _ => "",
                            }
                            .into(),
                            endpoint: endpoint.into(),
                        }
                    })
                    .collect();
                let active = items
                    .iter()
                    .position(|n| n.label == v.get_context())
                    .unwrap_or(0);
                v.set_contexts(model(items));
                v.set_context_cursor(active as i32);
            }
            Err(e) => v.set_context_error(format!("{e:#}").into()),
        }
    });
}

pub fn connect(ui: &AppWindow, app: &State, name: String) {
    let v = ui.global::<View>();
    let Some(item) = v.get_contexts().iter().find(|n| n.name == name.as_str()) else {
        return;
    };
    if v.get_dialog() != "contexts"
        || v.get_contexts_loading()
        || !crate::operations::begin_mutation(ui)
    {
        return;
    }
    let app = app.clone();
    let label = item.label;
    v.set_connecting(label.clone());
    v.set_context_error("".into());
    work(
        ui,
        move || docker::switch_context(&name),
        move |ui, result| {
            let v = ui.global::<View>();
            v.set_busy(false);
            v.set_connecting("".into());
            match result {
                Ok(info) => {
                    v.set_dialog("".into());
                    reset(ui, &app, info);
                    crate::notice(ui, &format!("Connected to {label}"), false);
                }
                Err(e) => {
                    v.set_context_error(
                        format!("Could not connect to {label}. {e}")
                            .chars()
                            .take(250)
                            .collect::<String>()
                            .into(),
                    );
                }
            }
        },
    );
}

fn reset(ui: &AppWindow, app: &State, info: docker::Info) {
    let v = ui.global::<View>();
    // Invalidate workers before issuing reads against the new daemon. Row keys,
    // names, and even container IDs can be identical across engines.
    v.set_generation(v.get_generation().wrapping_add(1));
    let disk = ui.global::<DiskState>();
    disk.invoke_clear_selection();
    disk.set_buckets(Default::default());
    disk.set_results(Default::default());
    disk.set_loaded(false);
    disk.set_busy(false);
    disk.set_selected(-1);
    disk.set_query("".into());
    disk.set_error("".into());
    disk.set_message("".into());
    disk.set_badge("".into());
    disk.set_volume_directory("".into());
    disk.set_reclaimable("".into());
    disk.set_percent("".into());
    disk.set_total("".into());
    disk.set_progress("".into());
    let logs = ui.global::<LogState>();
    crate::logs::deactivate(ui);
    logs.set_sources(Default::default());
    logs.set_next_sources(Default::default());
    logs.set_selection_count(0);
    logs.set_selection_label("All containers".into());
    logs.set_only_id("".into());
    logs.set_query("".into());
    logs.set_paused(false);
    logs.set_notice("".into());
    stats::reset();
    v.set_metrics(Default::default());
    v.set_charts(Default::default());
    v.set_rows(Default::default());
    v.set_choices(Default::default());
    v.set_selected(0);
    v.set_all_selected(false);
    v.set_build_count("".into());
    v.set_disk_badge("".into());
    v.set_summary("".into());
    v.set_last_sync("".into());
    host_usage(&v, None);
    engine_status(&v, &info);
    v.set_engine_error("".into());
    v.set_online(1);
    *app.borrow_mut() = Data {
        engine: info,
        ..Data::default()
    };
    let page = v.get_page();
    navigate(ui, app, page);
    if page != 0 {
        sidebar_counts(ui);
    }
}
