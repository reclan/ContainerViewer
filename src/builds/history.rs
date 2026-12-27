use super::*;
use crate::{
    BuildRun,
    resources::{build_tone, cache_percent, duration, model, time_label},
};
use chrono::{DateTime, Local};
use slint::Model;

// Keep older rows out of the main table and its bulk-delete model.
#[derive(Default)]
pub(super) struct Older {
    series: Option<(String, String)>,
    records: Vec<(Build, BuildMeta)>,
    pub(super) pending: Option<Job>,
}

impl Older {
    pub(super) fn metadata(&self, key: &str) -> Option<&BuildMeta> {
        self.records
            .iter()
            .find(|(b, _)| b.ref_id == key)
            .map(|(_, m)| m)
    }
    pub(super) fn cancel(&mut self) {
        if self.pending.take().is_some() {
            self.series = None;
        }
    }
}

impl Workspace {
    pub fn archived(&self, key: &str) -> Option<&Build> {
        self.older
            .records
            .iter()
            .find(|(b, _)| b.ref_id == key)
            .map(|(b, _)| b)
    }

    pub(super) fn find(&self, builds: &[Build], key: &str) -> Option<Build> {
        if self.ambiguous.contains(key) {
            return None;
        }
        let mut matches = builds.iter().filter(|b| same_id(&b.ref_id, key));
        if let Some(b) = matches.next() {
            return (b.ref_id == key && matches.next().is_none()).then(|| b.clone());
        }
        self.archived(key).cloned()
    }
}

pub(super) fn load(ui: &AppWindow, state: &State, d: &mut Data, force: bool) {
    let w = &mut d.workspace;
    let Some(sel) = &w.detail else { return };
    let build = sel.build.clone();
    let builder = build.ref_id.split('/').next().unwrap_or_default();
    let series = (builder.to_string(), build.name.clone());
    let same = w.older.series.as_ref() == Some(&series);
    if (same && !force) || d.builds.len() < 50 {
        return;
    }
    let job = Job::default();
    let stop = job.0.clone();
    let cancelled = stop.clone();
    w.older = Older {
        series: Some(series),
        records: if same {
            std::mem::take(&mut w.older.records)
        } else {
            Vec::new()
        },
        pending: Some(job),
    };
    let data = state.clone();
    let visible = d.builds.clone();
    work(
        ui,
        move || {
            build_details::related_candidates(&build, &visible, || {
                cancelled.load(Ordering::Acquire)
            })
        },
        move |ui, result| {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let mut d = data.borrow_mut();
            d.workspace.older.pending = None;
            if let Ok(related) = result {
                let reschedule = !related.ambiguous.is_empty();
                let w = &mut d.workspace;
                for key in related.ambiguous {
                    w.pending.remove(&key);
                    w.live.remove(&key);
                    w.meta.remove(&key);
                    w.ambiguous.insert(key);
                }
                w.older.records = related.records;
                if w.ambiguous
                    .contains(ui.global::<View>().get_detail_key().as_str())
                {
                    operations::close_detail(ui);
                    w.close(ui);
                    crate::notice(
                        ui,
                        "Another node has the same build ID. Details and deletion are disabled.",
                        true,
                    );
                }
                if reschedule {
                    // Remove newly ambiguous queued IDs and refill cancelled worker slots.
                    watch(ui, &data, &mut d);
                }
            } else {
                d.workspace.older.series = None;
            }
            render(ui, &mut d);
        },
    );
}

// Buildx references are builder/node/id. Keep the node out of the comparison
// so the same multi-node builder can schedule a run on a different worker.
fn related(a: &Build, ma: &BuildMeta, b: &Build, mb: &BuildMeta) -> bool {
    let same_origin = if !ma.repository.is_empty() || !mb.repository.is_empty() {
        ma.repository == mb.repository
    } else {
        !ma.context.is_empty() && ma.context == mb.context
    };
    same_origin
        && a.ref_id.split('/').next() == b.ref_id.split('/').next()
        && a.name == b.name
        && ma.target == mb.target
        && ma.dockerfile == mb.dockerfile
        && ma.platforms == mb.platforms
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some((values[values.len() / 2] + values[(values.len() - 1) / 2]) * 0.5)
}

fn runs(d: &Data, key: &str) -> Vec<(BuildRun, Option<f64>)> {
    let visible = d
        .builds
        .iter()
        .filter(|b| !d.workspace.ambiguous.contains(&b.ref_id))
        .map(|b| (b, d.workspace.metadata(b)));
    let older = d
        .workspace
        .older
        .records
        .iter()
        .filter(|(b, _)| !d.builds.iter().any(|v| same_id(&v.ref_id, &b.ref_id)))
        .map(|(b, m)| (b, Some(m)));
    let all = visible.chain(older);
    let Some((current, origin)) = all.clone().find(|(b, _)| b.ref_id == key) else {
        return vec![];
    };
    let mut matching: Vec<_> = all
        .filter_map(|(b, meta)| {
            if b.ref_id != key
                && (active(b)
                    || !origin
                        .zip(meta)
                        .is_some_and(|(ma, mb)| related(current, ma, b, mb)))
            {
                return None;
            }
            let start = DateTime::parse_from_rfc3339(&b.created).ok();
            Some((b, meta, start))
        })
        .collect();
    matching.sort_by_key(|(b, _, start)| (b.ref_id != key, std::cmp::Reverse(*start)));
    matching.truncate(30);
    matching.sort_by_key(|(_, _, start)| *start);
    matching
        .into_iter()
        .map(|(b, m, start)| {
            let t = duration(b, m);
            let platform = m
                .map(|m| m.platforms.join(", "))
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| "—".into());
            let (_, total, cached) = d.workspace.counts(b);
            let cached_label = if total == 0 {
                "—".to_string()
            } else {
                format!("{cached} / {total}")
            };
            let share = cache_percent(cached, total).map(|p| p / 100.);
            (
                BuildRun {
                    key: b.ref_id.as_str().into(),
                    id: b
                        .ref_id
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(8)
                        .collect::<String>()
                        .into(),
                    status: b.status.as_str().into(),
                    tone: build_tone(b),
                    created: start
                        .map(|s| {
                            s.with_timezone(&Local)
                                .format("%Y-%m-%d  %H:%M:%S")
                                .to_string()
                        })
                        .unwrap_or_else(|| "—".into())
                        .into(),
                    platform: platform.into(),
                    time: time_label(t).into(),
                    cached: cached_label.into(),
                    share: share.unwrap_or(-1.).min(1.) as f32,
                    fraction: -1.,
                },
                t,
            )
        })
        .collect()
}

pub(super) fn update(ui: &AppWindow, d: &Data) {
    let v = ui.global::<View>();
    if v.get_tab() != "History" {
        return;
    }
    let panel = ui.global::<BuildState>();
    panel.set_loading(!d.workspace.pending.is_empty() || d.workspace.older.pending.is_some());
    let mut runs = runs(d, &v.get_detail_key());
    let mut times: Vec<_> = runs.iter().filter_map(|(_, t)| *t).collect();
    let mid = median(&mut times);
    let top = times.last().copied().unwrap_or_default().max(0.3);
    for (run, time) in &mut runs {
        if let Some(t) = time {
            run.fraction = (*t / top) as f32;
        }
    }
    if panel
        .get_history()
        .iter()
        .eq(runs.iter().map(|(r, _)| r.clone()))
    {
        return;
    }
    panel.set_median_label(time_label(mid).into());
    panel.set_median(mid.map_or(-1., |t| (t / top) as f32));
    panel.set_ticks(model(
        (0..4)
            .map(|i| time_label(Some(top * i as f64 / 3.)).into())
            .collect(),
    ));
    panel.set_history(model(runs.into_iter().map(|(run, _)| run).collect()));
}

#[cfg(test)]
mod tests {
    use super::*;
    fn record(i: usize) -> Build {
        Build {
            ref_id: format!("builder/node/id{i}"),
            name: "apps/shop".into(),
            created: format!("2026-04-01T12:00:{i:02}Z"),
            ..Default::default()
        }
    }
    #[test]
    fn require_origin_and_match_target_filename_builder_and_platforms() {
        let a = record(1);
        let mut b = record(2);
        let mut m = BuildMeta::default();
        assert!(!related(&a, &m, &b, &m));
        m.repository = "https://example.org/shop".into();
        let mut other = m.clone();
        other.revision = "new-commit".into();
        assert!(related(&a, &m, &b, &other));
        other.target = "release".into();
        assert!(!related(&a, &m, &b, &other));
        other = m.clone();
        other.platforms.push("linux/arm64".into());
        assert!(!related(&a, &m, &b, &other));
        b.ref_id = "different/node/id2".into();
        assert!(!related(&a, &m, &b, &m));
    }
    #[test]
    fn limits_series_preserves_selected_and_does_not_invent_timings() {
        let mut d = Data::default();
        for i in 0..40 {
            let b = record(i);
            d.workspace.meta.insert(
                b.ref_id.clone(),
                BuildMeta {
                    context: "/src".into(),
                    ..Default::default()
                },
            );
            d.builds.push(b);
        }
        let list = runs(&d, "builder/node/id2");
        assert_eq!(list.len(), 30);
        assert_eq!(list[0].0.id, "id2");
        assert_eq!(list[29].0.id, "id39");
        assert_eq!(list[0].1, None);
        assert_eq!(list[0].0.share, -1.);
        assert_eq!(median(&mut [3., 4., 1., 99.]), Some(3.5));
        assert_eq!(median(&mut []), None);
    }
}
