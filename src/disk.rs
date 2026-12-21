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

fn render(ui: &AppWindow, mut data: Vec<docker::DiskCategory>) {
    let state = ui.global::<DiskState>();
    let total: u64 = data.iter().map(|d| d.size).sum();
    let reclaimable: u64 = data.iter().map(|d| d.reclaimable).sum();
    state.set_total(size(total));
    state.set_reclaimable(size(reclaimable));
    state.set_percent(percent(fraction(reclaimable, total)));
    let order = ["images", "containers", "volumes", "cache"];
    data.sort_by_key(|d| order.iter().position(|k| *k == d.kind));
    let mut start = 0.0;
    let groups: Vec<_> = data
        .into_iter()
        .map(|d| {
            let share = fraction(d.size, total);
            let title = match d.kind.as_str() {
                "images" => "Images",
                "containers" => "Containers",
                "volumes" => "Volumes",
                "cache" => "Build cache",
                _ => &d.kind,
            };
            let group = DiskBucket {
                title: title.into(),
                kind: d.kind.into(),
                total: d.total.to_string().into(),
                active: d.active.to_string().into(),
                unused: d.total.saturating_sub(d.active).to_string().into(),
                size: size(d.size),
                reclaimable: size(d.reclaimable),
                percent: percent(share),
                start,
                share,
                entries: entries(d.items),
            };
            start += share;
            group
        })
        .collect();
    if state.get_selected() >= groups.len() as i32 {
        state.set_selected(-1);
    }
    state.set_buckets(ModelRc::new(VecModel::from(groups)));
    state.set_loaded(true);
    filter(ui);
}

pub fn refresh(ui: &AppWindow) {
    let state = ui.global::<DiskState>();
    if ui.global::<View>().get_busy() || state.get_busy() || state.get_stage() != 0 {
        return;
    }
    state.set_busy(true);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = docker::disk();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let state = ui.global::<DiskState>();
            state.set_busy(false);
            match result {
                Ok(data) => {
                    state.set_error("".into());
                    render(&ui, data);
                }
                Err(e) => {
                    state.set_stage(0);
                    state.set_error(e.to_string().into());
                }
            }
        });
    });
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
    if jobs.is_empty() || !operations::begin_mutation(ui) {
        return;
    }

    state.set_stage(0);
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
            crate::refresh(ui, &app, true);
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
        assert_eq!(percent(fraction(0, 0)), "0.0%");
        assert_eq!(percent(fraction(10, 1_000_000)), "<0.1%");
        assert_eq!(percent(fraction(12, 30)), "40.0%");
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
