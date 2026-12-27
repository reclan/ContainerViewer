//! Disk accounting and the explicitly confirmed, category-specific Docker prune actions.
use crate::{AppWindow, DiskBucket, DiskEntry, DiskState, State, View, docker, operations, work};
use chrono::{DateTime, Local};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

fn size(bytes: u64) -> SharedString {
    // Docker system df uses decimal units.
    let mut value = bytes as f64;
    for unit in ["B", "kB", "MB", "GB", "TB", "PB", "EB"] {
        if value < 1000.0 {
            let number = format!("{value:.2}");
            return format!(
                "{} {unit}",
                number.trim_end_matches('0').trim_end_matches('.')
            )
            .into();
        }
        value /= 1000.0;
    }
    unreachable!()
}

fn fraction(n: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (n as f32 / total as f32).min(1.0)
    }
}

fn percent(ratio: f32) -> SharedString {
    if ratio > 0.0 && ratio < 0.001 {
        "<0.1%".into()
    } else {
        format!("{:.1}%", ratio * 100.0).into()
    }
}

fn date(stamp: &str) -> SharedString {
    if stamp.is_empty() {
        return "—".into();
    }
    DateTime::parse_from_rfc3339(stamp)
        .map(|t| {
            t.with_timezone(&Local)
                .format("%b %-d, %Y")
                .to_string()
                .into()
        })
        .unwrap_or_else(|_| stamp.into())
}

fn entries(mut items: Vec<docker::DiskItem>) -> ModelRc<DiskEntry> {
    items.sort_by_key(|i| std::cmp::Reverse(i.size));
    let rows: Vec<_> = items
        .into_iter()
        .map(|i| {
            let id = i.id.trim_start_matches("sha256:");
            let name = if i.name.is_empty() { id } else { &i.name };
            DiskEntry {
                name: name.into(),
                id: id.into(),
                active: i.active,
                size: size(i.size),
                created: date(&i.created),
                last_used: date(&i.last_used),
                shared: size(i.shared_size),
                unique: size(i.unique_size),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn filter(ui: &AppWindow) {
    let state = ui.global::<DiskState>();
    if state.get_selected() == -1 {
        let query = ui.global::<View>().get_query().trim().to_lowercase();
        let visible: Vec<_> = state
            .get_buckets()
            .iter()
            .enumerate()
            .filter(|(_, group)| {
                state.invoke_chosen(group.kind.clone()) || category_matches(group, &query)
            })
            .map(|(index, _)| index as i32)
            .collect();
        if !state
            .get_visible_indices()
            .iter()
            .eq(visible.iter().copied())
        {
            state.set_visible_indices(ModelRc::new(VecModel::from(visible)));
        }
        state.set_results(ModelRc::default());
        return;
    }
    let Some(group) = state.get_buckets().row_data(state.get_selected() as usize) else {
        state.set_results(ModelRc::default());
        return;
    };
    let query = state.get_query().trim().to_lowercase();
    if query.is_empty() {
        state.set_results(group.entries);
    } else {
        let found: Vec<_> = group
            .entries
            .iter()
            .filter(|item| {
                item.name.to_lowercase().contains(&query) || item.id.to_lowercase().contains(&query)
            })
            .collect();
        state.set_results(ModelRc::new(VecModel::from(found)));
    }
}

fn category_matches(group: &DiskBucket, query: &str) -> bool {
    query.is_empty()
        || [&group.kind, &group.title, &group.category]
            .iter()
            .any(|label| label.to_lowercase().contains(query))
}

// The UI distinguishes active workloads from stopped container layers.
// Dangling images are an alternative scope of image cleanup, never extra storage.
fn breakdown(data: Vec<docker::DiskCategory>) -> Vec<docker::DiskCategory> {
    let mut groups = Vec::new();
    for mut d in data {
        match d.kind.as_str() {
            "images" => {
                // system df emits the image ID as the name only when the repository is absent.
                let items: Vec<_> = d
                    .items
                    .iter()
                    .filter(|item| !item.active && !item.id.is_empty() && item.id == item.name)
                    .cloned()
                    .collect();
                if items.is_empty() {
                    groups.push(d);
                    continue;
                }
                // Docker reports one reclaimable total for all images. Estimate a
                // subset from unique layers, never from the sum of shared sizes.
                let amount = if items.len() == d.total.saturating_sub(d.active) {
                    d.reclaimable
                } else {
                    items
                        .iter()
                        .fold(0u64, |sum, i| sum.saturating_add(i.unique_size))
                        .min(d.reclaimable)
                };
                groups.push(d);
                groups.push(docker::DiskCategory {
                    kind: "dangling".into(),
                    total: items.len(),
                    size: amount,
                    reclaimable: amount,
                    items,
                    ..Default::default()
                });
            }
            "containers" => {
                let (active, inactive): (Vec<_>, Vec<_>) =
                    d.items.into_iter().partition(|item| item.active);
                // A paused or restarting workload can be missed by an older
                // client's summary. Always protect it in the detailed list.
                d.active = d.active.max(active.len()).min(d.total);
                let stopped_size = if d.total == d.active {
                    0
                } else {
                    d.reclaimable.min(d.size)
                };
                groups.push(docker::DiskCategory {
                    kind: "active".into(),
                    total: d.active,
                    active: d.active,
                    size: d.size - stopped_size,
                    reclaimable: 0,
                    items: active,
                });
                d.total = d.total.saturating_sub(d.active);
                d.active = 0;
                d.size = stopped_size;
                d.reclaimable = stopped_size;
                d.items = inactive;
                groups.push(d);
            }
            _ => groups.push(d),
        }
    }
    let order = [
        "images",
        "dangling",
        "cache",
        "containers",
        "volumes",
        "active",
    ];
    groups.sort_by_key(|d| order.iter().position(|kind| *kind == d.kind));
    groups
}

fn display_size(bytes: u64) -> SharedString {
    match bytes {
        0 => "0.0 GB".into(),
        100_000_000..1_000_000_000 if bytes.is_multiple_of(100_000_000) => {
            format!("{:.1} GB", bytes as f64 / 1e9).into()
        }
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6).into(),
        1_000_000_000..1_000_000_000_000 => format!("{:.1} GB", bytes as f64 / 1e9).into(),
        _ => size(bytes),
    }
}

pub fn badge(n: u64) -> SharedString {
    format!("{:.1}G", n as f64 / 1e9).into()
}

fn reclaimable_total(groups: &[docker::DiskCategory]) -> u64 {
    // Count the adjusted container layers and include dangling images only
    // through their parent images category.
    groups
        .iter()
        .filter(|group| group.kind != "dangling")
        .map(|group| group.reclaimable)
        .sum()
}

fn render(ui: &AppWindow, data: Vec<docker::DiskCategory>, volume_directory: String) {
    let state = ui.global::<DiskState>();
    state.set_volume_directory(volume_directory.into());
    let total: u64 = data.iter().map(|d| d.size).sum();
    let mut data = breakdown(data);
    let reclaimable = reclaimable_total(&data);
    state.set_total(display_size(total));
    state.set_reclaimable(display_size(reclaimable));
    state.set_badge(badge(reclaimable));
    state.set_percent(percent(fraction(reclaimable, total)));
    let previous = state.get_buckets().row_data(state.get_selected() as usize);
    // A poll can lose a category while the user is choosing what to prune.
    // Keep the checked row visible and block cleanup until they uncheck it.
    for group in state.get_buckets().iter() {
        if state.invoke_chosen(group.kind.clone())
            && !data
                .iter()
                .any(|category| category.kind == group.kind.as_str())
        {
            data.push(docker::DiskCategory {
                kind: group.kind.to_string(),
                ..Default::default()
            });
        }
    }
    let mut start = 0.0;
    let mut amounts = Vec::new();
    let groups: Vec<_> = data
        .into_iter()
        .map(|d| {
            let (title, category, unit) = match d.kind.as_str() {
                "images" => ("Images", "Unused & Dangling Images", "image"),
                "dangling" => ("Dangling images", "Dangling Images Only", "image"),
                "containers" => (
                    "Stopped containers",
                    "Stopped Container Layers",
                    "container",
                ),
                "volumes" => ("Volumes", "Orphaned Local Volumes", "volume"),
                "cache" => ("BuildKit cache", "BuildKit Layer Cache", "layer"),
                "active" => (
                    "Active containers",
                    "Active Workloads (Protected)",
                    "container",
                ),
                _ => ("Other", "Other", "item"),
            };
            let share = if d.kind == "dangling" {
                0.0
            } else {
                fraction(d.size, total)
            };
            let unused = d.total.saturating_sub(d.active);
            let count = if d.kind == "active" { d.active } else { unused };
            let eligible = d.kind != "active"
                && unused > 0
                && (d.items.is_empty() || d.items.iter().any(|item| !item.active));
            if eligible {
                amounts.push((d.kind.clone(), d.reclaimable));
            }
            let group = DiskBucket {
                title: title.into(),
                category: category.into(),
                kind: d.kind.into(),
                eligible,
                count: format!("{count} {unit}{}", if count == 1 { "" } else { "s" }).into(),
                total: d.total.to_string().into(),
                active: d.active.to_string().into(),
                unused: unused.to_string().into(),
                size: display_size(d.size),
                reclaimable: display_size(d.reclaimable),
                percent: percent(share),
                start,
                share,
                entries: entries(d.items),
            };
            start += share;
            group
        })
        .collect();

    // Preserve the drilldown by category even when an older CLI omits a row.
    let selected = previous.and_then(|old| groups.iter().position(|g| g.kind == old.kind));
    if selected.is_none() {
        state.set_selected(-1);
    }
    state.set_buckets(ModelRc::new(VecModel::from(groups)));
    state.set_selected(selected.map_or(-1, |index| index as i32));

    let weak = ui.as_weak();
    state.on_recalculate(move || {
        let Some(ui) = weak.upgrade() else { return };
        let state = ui.global::<DiskState>();
        let (selected, sum) = amounts
            .iter()
            .filter(|(kind, _)| state.invoke_chosen(kind.as_str().into()))
            .fold((0, 0u64), |(count, sum), (_, bytes)| {
                (count + 1, sum + bytes)
            });
        state.set_unavailable(selected != state.get_count());
        state.set_estimate(display_size(sum));
        filter(&ui);
    });
    state.invoke_recalculate();
    state.set_loaded(true);
}

pub fn refresh(ui: &AppWindow) {
    let state = ui.global::<DiskState>();
    if ui.global::<View>().get_busy() || state.get_busy() || state.get_stage() != 0 {
        return;
    }
    state.set_busy(true);
    work(
        ui,
        || {
            docker::disk().map(|data| {
                let volume_directory = data
                    .iter()
                    .find_map(docker::DiskCategory::volume_directory)
                    .unwrap_or_default();
                (data, volume_directory)
            })
        },
        |ui, result| {
            let state = ui.global::<DiskState>();
            state.set_busy(false);
            match result {
                Ok((data, volume_directory)) => {
                    state.set_error("".into());
                    render(ui, data, volume_directory);
                }
                Err(e) => {
                    state.set_stage(0);
                    state.set_error(e.to_string().into());
                }
            }
        },
    );
}

// Docker and BuildKit use different labels. Show the daemon's reported numbers
// rather than summing image layers, which can be shared across resources.
fn reclaimed(output: &str) -> Option<&str> {
    output.lines().rev().find_map(|line| {
        let (label, value) = line.split_once(':')?;
        let value = value.trim();
        (matches!(label.trim(), "Total reclaimed space" | "Total")
            && value.starts_with(|c: char| c.is_ascii_digit())
            && value.ends_with('B'))
        .then_some(value)
    })
}

fn prune(ui: &AppWindow, app: &State) {
    let state = ui.global::<DiskState>();
    let view = ui.global::<View>();
    if view.get_page() != 5
        || !view.get_dialog().is_empty()
        || state.get_busy()
        || state.get_stage() != 2
        || !state.get_loaded()
        || !state.get_error().is_empty()
        || (state.get_images() && state.get_dangling())
        || (state.get_volumes() && !state.get_acknowledged())
    {
        return;
    }

    // Prune stopped containers last so their volumes and images keep their references.
    let jobs: Vec<_> = [
        (state.get_volumes(), "volumes", "unused volumes"),
        (state.get_images(), "images", "unused images"),
        (
            state.get_dangling() && !state.get_images(),
            "dangling",
            "dangling images",
        ),
        (state.get_cache(), "cache", "build cache"),
        (state.get_containers(), "containers", "stopped containers"),
    ]
    .into_iter()
    .filter(|(checked, ..)| *checked)
    .collect();
    if jobs.is_empty()
        || !jobs.iter().all(|(_, kind, _)| {
            state
                .get_buckets()
                .iter()
                .any(|b| b.kind == *kind && b.eligible)
        })
        || !operations::begin_mutation(ui)
    {
        return;
    }

    state.set_stage(0);
    state.invoke_clear_selection();
    state.set_busy(true);
    state.set_message("".into());
    state.set_failed(false);
    state.set_progress("Starting cleanup…".into());
    let weak = ui.as_weak();
    let app = app.clone();
    work(
        ui,
        move || {
            let mut failure = None;
            let mut amounts = Vec::new();
            for (i, (_, kind, title)) in jobs.iter().enumerate() {
                let status = format!("Removing {title}…   {} of {}", i + 1, jobs.len());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    let disk = ui.global::<DiskState>();
                    if !disk.get_progress().is_empty() {
                        disk.set_progress(status.into());
                    }
                });
                match docker::prune(kind) {
                    Ok(output) => {
                        if let Some(amount) = reclaimed(&output) {
                            amounts.push(format!("{amount} from {title}"));
                        }
                    }
                    Err(e) => {
                        failure = Some(format!(
                            "Cleanup stopped after {i} of {} steps. Could not remove {title}. {e}",
                            jobs.len()
                        ));
                        break;
                    }
                }
            }
            (failure, amounts)
        },
        move |ui, (failure, amounts)| {
            ui.global::<View>().set_busy(false);
            let state = ui.global::<DiskState>();
            state.set_busy(false);
            state.set_progress("".into());
            state.set_failed(failure.is_some());
            let message = failure.unwrap_or_else(|| {
                if amounts.is_empty() {
                    "Cleanup complete.".to_owned()
                } else {
                    format!("Reclaimed {}.", amounts.join(", "))
                }
            });
            state.set_message(message.into());
            // The user may have navigated to another list during cleanup.
            // Replace any in-flight pre-cleanup read of the currently visible page.
            crate::refresh(ui, &app, crate::Refresh::Reload);
        },
    );
}

pub fn init(ui: &AppWindow, app: &State) {
    let state = ui.global::<DiskState>();
    let weak = ui.as_weak();
    state.on_filter(move || {
        if let Some(ui) = weak.upgrade() {
            filter(&ui);
        }
    });
    let weak = ui.as_weak();
    let app = app.clone();
    state.on_prune(move || {
        if let Some(ui) = weak.upgrade() {
            prune(&ui, &app);
        }
    });
    let weak = ui.as_weak();
    state.on_reload(move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_units_and_tiny_shares() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(56_230), "56.23 kB");
        assert_eq!(size(10_000_000_000), "10 GB");
        assert_eq!(display_size(300_000_000), "0.3 GB");
        assert_eq!(display_size(34_200_000), "34.2 MB");
        assert_eq!(badge(11_900_000_000), "11.9G");
        assert_eq!(badge(0), "0.0G");
        assert_eq!(display_size(13_570_000_000), "13.6 GB");
        assert_eq!(percent(fraction(0, 0)), "0.0%");
        assert_eq!(percent(fraction(10, 1_000_000)), "<0.1%");
        assert_eq!(percent(fraction(12, 30)), "40.0%");
    }

    #[test]
    fn category_filter_accepts_display_names_and_kinds() {
        let bucket = DiskBucket {
            kind: "cache".into(),
            title: "BuildKit cache".into(),
            category: "BuildKit Layer Cache".into(),
            ..Default::default()
        };
        for query in ["", "cache", "buildkit cache", "layer"] {
            assert!(category_matches(&bucket, query));
        }
        assert!(!category_matches(&bucket, "image"));
    }

    #[test]
    fn active_layers_are_separate_and_protected() {
        let groups = breakdown(vec![docker::DiskCategory {
            kind: "containers".into(),
            total: 2,
            active: 1,
            size: 800,
            reclaimable: 300,
            items: vec![
                docker::DiskItem {
                    active: true,
                    ..Default::default()
                },
                docker::DiskItem::default(),
            ],
        }]);
        let [stopped, active] = groups.as_slice() else {
            panic!("expected two groups")
        };
        assert_eq!(stopped.kind, "containers");
        assert_eq!((stopped.total, stopped.active, stopped.size), (1, 0, 300));
        assert!(!stopped.items[0].active);
        assert_eq!(active.kind, "active");
        assert_eq!((active.total, active.active, active.size), (1, 1, 500));
        assert!(active.items[0].active);
        assert_eq!(active.reclaimable, 0);
        assert_eq!(stopped.size + active.size, 800);
    }

    #[test]
    fn badge_excludes_protected_containers_missed_by_the_summary() {
        let groups = breakdown(vec![docker::DiskCategory {
            kind: "containers".into(),
            total: 1,
            active: 0,
            size: 300_000_000,
            reclaimable: 300_000_000,
            items: vec![docker::DiskItem {
                active: true,
                ..Default::default()
            }],
        }]);
        assert_eq!(reclaimable_total(&groups), 0);
        assert_eq!(badge(reclaimable_total(&groups)), "0.0G");
    }

    #[test]
    fn dangling_estimate_excludes_in_use_images_and_shared_layers() {
        let image = |id: &str, name: &str, active| docker::DiskItem {
            id: id.into(),
            name: name.into(),
            active,
            size: 120,
            shared_size: 100,
            unique_size: 20,
            ..Default::default()
        };
        let mut images = docker::DiskCategory {
            kind: "images".into(),
            total: 3,
            active: 1,
            size: 160,
            reclaimable: 40,
            items: vec![
                image("aa", "aa", false),
                image("bb", "bb", true),
                image("cc", "example:latest", false),
            ],
        };
        let groups = breakdown(vec![images.clone()]);
        assert_eq!(groups[0].size, 160);
        assert_eq!(groups[0].reclaimable, 40);
        assert_eq!(groups[1].kind, "dangling");
        assert_eq!(groups[1].total, 1);
        assert_eq!(groups[1].items[0].id, "aa");
        assert_eq!(groups[1].reclaimable, 20);
        assert_eq!(reclaimable_total(&groups), 40);

        // When all unused images are dangling, prefer the daemon's estimate.
        images.items.pop();
        images.total = 2;
        images.reclaimable = 24;
        assert_eq!(breakdown(vec![images])[1].reclaimable, 24);
    }

    #[test]
    fn reclaim_reports_ignore_resource_lists() {
        assert_eq!(
            reclaimed("Deleted Images:\nexample:dev\nTotal reclaimed space: 24.8MB"),
            Some("24.8MB")
        );
        assert_eq!(reclaimed("ID\tSIZE\nTotal:\t0B\n"), Some("0B"));
        assert_eq!(reclaimed("Deleted volumes:\nexample"), None);
    }
}
