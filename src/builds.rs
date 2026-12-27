//! A workspace belongs to one Docker context. Workers never own a Slint model.
mod history;
mod stages;

use crate::{
    AppWindow, BuildInfo, BuildState, LogState, State, View, build_info,
    docker::{
        Build,
        build_details::{self, BuildMeta},
        build_steps::{self, BuildSteps},
        unique_builds,
    },
    operations,
    resources::{Data, strings},
    work,
};
use slint::{ComponentHandle, Timer, TimerMode};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Default)]
struct Job(Arc<AtomicBool>);

impl Drop for Job {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Default)]
struct Stream {
    job: Job,
    // Coalesce intermediate snapshots even if the UI is busy.
    latest: Arc<Mutex<Option<stages::Snapshot>>>,
    scanning: bool,
}

impl Stream {
    fn take_detail(
        &mut self,
        searching: bool,
        scanning: bool,
        progress: impl FnOnce(&BuildSteps),
    ) -> Option<stages::Snapshot> {
        // Give a completed search one UI tick to show its hits before the
        // next snapshot starts another scan. Only the newest snapshot waits.
        let was_scanning = std::mem::replace(&mut self.scanning, scanning);
        let mut latest = self.latest.lock().unwrap();
        progress(&latest.as_ref()?.timing);
        if scanning || (searching && was_scanning) {
            return None;
        }
        latest.take()
    }
}

#[derive(Default)]
pub struct Workspace {
    meta: HashMap<String, BuildMeta>,
    queue: VecDeque<String>,
    pending: HashMap<String, Job>,
    metadata_dirty: bool,
    failed: HashSet<String>,
    pub ambiguous: HashSet<String>,
    live: HashMap<String, Stream>,
    progress: HashMap<String, (usize, usize, usize)>,
    detail: Option<Selection>,
    older: history::Older,
}

#[derive(Default)]
struct Selection {
    build: Build,
    platform: String,
    // Keep the token until the selection is invalidated, including after a
    // successful load. Switching among the inspector tabs reuses the result.
    info: Option<Job>,
    stream: Option<Stream>,
    logs: stages::Stages,
}

impl Selection {
    fn invalidate(&mut self, build: &Build, tab: &str) {
        self.build = build.clone();
        self.info = None;
        self.stream = None;
        if !self.needs_steps(tab, true) {
            self.logs = Default::default();
        }
    }

    fn needs_info(&self, tab: &str, request: Request) -> bool {
        // On error allow the next user action to retry, without polling a
        // broken inspector or preventing the table's metadata-only lookup.
        self.info.is_none()
            && !matches!(request, Request::Poll)
            && matches!(tab, "Info" | "Source" | "Error")
    }

    fn needs_steps(&self, tab: &str, refresh: bool) -> bool {
        self.stream.is_none()
            && (active(&self.build)
                || (matches!(tab, "Info" | "Logs") && (refresh || !self.logs.loaded())))
    }
}

enum Request {
    Open,
    Poll,
    Refresh,
}

impl Request {
    fn defer_logs(&self, tab: &str, scanning: bool) -> bool {
        matches!(self, Self::Poll) && tab == "Logs" && scanning
    }
}

pub(super) fn active(b: &Build) -> bool {
    b.status.eq_ignore_ascii_case("running")
}

fn same_id(a: &str, b: &str) -> bool {
    a.rsplit('/').next() == b.rsplit('/').next()
}

impl Workspace {
    // Rebuild on inventory or detail changes. Workers consume the queue in
    // order without rescanning all the rows before each inspect request.
    fn schedule<'a>(&mut self, builds: &'a [Build]) -> Vec<&'a Build> {
        self.queue.clear();
        let mut live = Vec::new();
        for b in unique_builds(builds) {
            let key = &b.ref_id;
            let selected = self.detail.as_ref().filter(|s| s.build.ref_id == *key);
            if self.ambiguous.contains(key) || selected.is_some_and(|s| s.info.is_some()) {
                continue;
            }
            if selected.is_none()
                && active(b)
                && self.live.len() + live.len() < 4
                && !self.live.contains_key(key)
            {
                live.push(b);
            }
            if !self.meta.contains_key(key)
                && !self.pending.contains_key(key)
                && !self.failed.contains(key)
            {
                // Logs and History do not need the archive, but the table
                // and related-run matching still need the basic metadata.
                if selected.is_some() {
                    self.queue.push_front(key.clone());
                } else {
                    self.queue.push_back(key.clone());
                }
            }
        }
        live
    }

    fn next_inspect(&mut self) -> Option<(String, Arc<AtomicBool>)> {
        if self.pending.len() >= 2 {
            return None;
        }
        let key = self.queue.pop_front()?;
        let stop = self.pending.entry(key.clone()).or_default().0.clone();
        Some((key, stop))
    }

    fn finish_inspect(&mut self, key: String, meta: Option<BuildMeta>) -> bool {
        self.pending.remove(&key);
        if let Some(meta) = meta {
            self.meta.insert(key, meta);
            self.metadata_dirty = true;
        } else {
            self.failed.insert(key);
        }
        self.pending.is_empty() && self.queue.is_empty()
    }

    pub fn metadata(&self, b: &Build) -> Option<&BuildMeta> {
        self.meta
            .get(&b.ref_id)
            .or_else(|| self.older.metadata(&b.ref_id))
    }
    pub fn counts(&self, b: &Build) -> (usize, usize, usize) {
        if active(b)
            && let Some(&counts) = self.progress.get(&b.ref_id)
            && counts.1 >= b.total_steps
            && counts.0 >= b.completed_steps
        {
            return counts;
        }
        if let Some(m) = self.metadata(b)
            && m.total_steps > b.total_steps
        {
            return (m.completed_steps, m.total_steps, m.cached_steps);
        }
        (b.completed_steps, b.total_steps, b.cached_steps)
    }
    pub fn filters(&self, ui: &AppWindow, builds: &[Build]) {
        use slint::Model;
        let panel = ui.global::<BuildState>();
        let mut platforms: Vec<_> = builds
            .iter()
            .filter_map(|b| self.meta.get(&b.ref_id))
            .flat_map(|m| m.platforms.iter().map(String::as_str))
            .collect();
        platforms.sort_unstable();
        platforms.dedup();
        platforms.insert(0, "All platforms");
        if panel
            .get_platforms()
            .iter()
            .map(|s| s.to_string())
            .ne(platforms.iter().copied())
        {
            panel.set_platforms(strings(&platforms));
        }
        let mut builders: Vec<_> = builds
            .iter()
            .filter_map(|b| b.ref_id.split_once('/').map(|p| p.0))
            .collect();
        builders.sort_unstable();
        builders.dedup();
        builders.insert(0, "All builders");
        if panel
            .get_builders()
            .iter()
            .map(|s| s.to_string())
            .ne(builders.iter().copied())
        {
            panel.set_builders(strings(&builders));
        }
    }
    pub fn leave(&mut self, ui: &AppWindow) {
        self.older = Default::default();
        self.queue.clear();
        self.pending.clear();
        self.metadata_dirty = false;
        self.live.clear();
        self.progress.clear();
        self.close(ui);
        let panel = ui.global::<BuildState>();
        panel.set_platform(Default::default());
        panel.set_builder(Default::default());
    }
    pub fn close(&mut self, ui: &AppWindow) {
        self.detail = None;
        build_info::clear(ui);
        stages::reset(ui);
        ui.global::<BuildState>().set_history(Default::default());
    }
}
fn failed(b: &Build) -> bool {
    matches!(b.status.to_ascii_lowercase().as_str(), "failed" | "error")
}

pub fn init(ui: &AppWindow, state: &State) -> Timer {
    let weak = ui.as_weak();
    let data = state.clone();
    ui.global::<BuildInfo>()
        .on_choose_platform(move |platform| {
            let Some(ui) = weak.upgrade() else { return };
            let mut d = data.borrow_mut();
            if let Some(item) = d.workspace.detail.as_mut() {
                item.platform = platform.to_string();
                build_info::clear(&ui);
                if let Some(steps) = item.logs.steps.as_ref() {
                    build_info::timing(&ui, &steps.timing);
                }
                load_info(&ui, &data, item);
            }
        });
    stages::init(ui, state);
    let timer = Timer::default();
    let weak = ui.as_weak();
    let state = state.clone();
    let mut second = std::time::Instant::now();
    timer.start(TimerMode::Repeated, Duration::from_millis(180), move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.global::<View>().get_page() != 4 {
            return;
        }
        let mut d = state.borrow_mut();
        let ws = &mut d.workspace;
        let mut dirty = ws.metadata_dirty;
        for (id, stream) in &ws.live {
            if let Some(snapshot) = stream.latest.lock().unwrap().take() {
                dirty |= update_progress(&mut ws.progress, id, &snapshot.timing);
            }
        }
        if let Some(sel) = ws.detail.as_mut()
            && let Some(stream) = &mut sel.stream
        {
            let visible = ui.global::<View>().get_tab() == "Logs";
            let logs = ui.global::<LogState>();
            let latest = stream.take_detail(
                visible && !logs.get_find_query().is_empty(),
                visible && logs.get_scanning(),
                |steps| {
                    if active(&sel.build) {
                        dirty |= update_progress(&mut ws.progress, &sel.build.ref_id, steps);
                    }
                },
            );
            if let Some(snapshot) = latest {
                sel.logs.apply(&ui, Ok(snapshot));
            }
        }
        if second.elapsed() >= Duration::from_secs(1) && d.builds.iter().any(active) {
            second = std::time::Instant::now();
            if let Some(sel) = &d.workspace.detail
                && active(&sel.build)
                && let Some(elapsed) = crate::resources::duration(&sel.build, None)
            {
                ui.global::<BuildInfo>()
                    .set_step_elapsed(format!("{elapsed:.1}s").into());
                stages::clock(
                    &ui,
                    Some(elapsed),
                    sel.logs.steps.as_ref().and_then(|s| s.timing.elapsed),
                );
            }
            dirty = true;
        }
        if dirty {
            render(&ui, &mut d);
        }
    });
    timer
}

fn render(ui: &AppWindow, d: &mut Data) {
    d.workspace.metadata_dirty = false;
    d.render(ui);
    history::update(ui, d);
}

// Repeated vertex events and log messages can change the inspector without
// changing the three counters in the list. Elapsed time has its own clock.
fn update_progress(
    progress: &mut HashMap<String, (usize, usize, usize)>,
    key: &str,
    steps: &BuildSteps,
) -> bool {
    let counts = (steps.completed, steps.steps.len(), steps.cached);
    if progress.get(key) == Some(&counts) {
        return false;
    }
    progress.insert(key.to_owned(), counts);
    true
}

fn load_info(ui: &AppWindow, state: &State, item: &mut Selection) {
    let stop = item.info.insert(Job::default()).0.clone();
    let cancelled = stop.clone();
    let key = item.build.ref_id.clone();
    let selected = key.clone();
    let platform = item.platform.clone();
    let data = state.clone();
    work(
        ui,
        move || build_details::build_details(&key, &platform, || cancelled.load(Ordering::Acquire)),
        move |ui, result| {
            if stop.load(Ordering::Acquire)
                || ui.global::<View>().get_detail_key() != selected.as_str()
            {
                return;
            }
            let mut d = data.borrow_mut();
            match result {
                Ok(details) => {
                    build_info::show(ui, &details);
                    d.workspace.pending.remove(&selected);
                    d.workspace.meta.insert(selected, details.meta);
                    render(ui, &mut d);
                }
                Err(e) => {
                    if let Some(sel) = d.workspace.detail.as_mut() {
                        sel.info = None;
                    }
                    ui.global::<BuildInfo>()
                        .set_notice(format!("Build information unavailable · {e}").into());
                    if ui.global::<View>().get_tab() == "History" {
                        watch(ui, &data, &mut d);
                        history::update(ui, &d);
                    }
                }
            }
        },
    );
}

fn stream(ui: &AppWindow, state: &State, build: Build, detail: bool) -> Stream {
    let stream = Stream::default();
    let updates = stream.latest.clone();
    let stop = stream.job.0.clone();
    let cancelled = stop.clone();
    let key = build.ref_id.clone();
    let running = active(&build);
    let state = state.clone();
    work(
        ui,
        move || {
            build_steps::read(
                &build,
                running,
                detail,
                || cancelled.load(Ordering::Acquire),
                |s| {
                    let prepared = stages::Snapshot::new(s, detail);
                    *updates.lock().unwrap() = Some(prepared);
                },
            )
            .map(|s| stages::Snapshot::new(s, detail))
        },
        move |ui, result| {
            if stop.load(Ordering::Acquire) {
                return;
            }
            let mut d = state.borrow_mut();
            let w = &mut d.workspace;
            let dirty = running
                && result.as_ref().is_ok_and(|snapshot| {
                    !snapshot.timing.steps.is_empty()
                        && update_progress(&mut w.progress, &key, &snapshot.timing)
                });
            if detail {
                if let Some(sel) = w.detail.as_mut() {
                    sel.stream = None;
                    sel.logs.apply(ui, result);
                }
            } else {
                w.live.remove(&key);
            }
            if detail || dirty {
                render(ui, &mut d);
            }
        },
    );
    stream
}

// Only two lightweight inspect requests at a time. Never export an archive for a table row.
fn enrich(ui: &AppWindow, state: &State, w: &mut Workspace) {
    while let Some((key, stop)) = w.next_inspect() {
        let cancelled = stop.clone();
        let id = key.clone();
        let data = state.clone();
        work(
            ui,
            move || build_details::inspect_meta(&id, || cancelled.load(Ordering::Acquire)),
            move |ui, result| {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let mut d = data.borrow_mut();
                let w = &mut d.workspace;
                // The progress timer batches intermediate results. Flush the
                // last one immediately, including the loading indicator.
                if w.finish_inspect(key, result.ok()) {
                    render(ui, &mut d);
                } else {
                    enrich(ui, &data, w);
                }
            },
        );
    }
}

pub fn inventory(ui: &AppWindow, state: &State, force: bool) {
    let mut d = state.borrow_mut();
    let Data {
        workspace: w,
        builds,
        ..
    } = &mut *d;
    let keys: HashSet<_> = unique_builds(builds).map(|b| b.ref_id.as_str()).collect();
    let running: HashSet<_> = builds
        .iter()
        .filter(|b| active(b) && keys.contains(b.ref_id.as_str()))
        .map(|b| b.ref_id.as_str())
        .collect();
    w.ambiguous.retain(|k| keys.contains(k.as_str()));
    w.progress.retain(|k, _| running.contains(k.as_str()));
    w.live.retain(|k, _| running.contains(k.as_str()));
    w.meta.retain(|k, m| {
        keys.contains(k.as_str())
            && (running.contains(k.as_str()) || !m.status.eq_ignore_ascii_case("running"))
    });
    w.pending.retain(|k, _| keys.contains(k.as_str()));
    w.failed.retain(|k| !force && keys.contains(k.as_str()));
    let key = ui.global::<View>().get_detail_key();
    let current = w.find(builds, key.as_str());
    if key.is_empty() || current.is_none() {
        if !key.is_empty() {
            operations::close_detail(ui);
        }
        if w.detail.is_some() {
            w.older = Default::default();
            w.close(ui);
        }
    } else if let Some(b) = current {
        let request = if force {
            Request::Refresh
        } else {
            Request::Poll
        };
        select(ui, state, w, &b, request);
    }
    watch(ui, state, &mut d);
    if force && ui.global::<View>().get_tab() == "History" {
        history::load(ui, state, &mut d, true);
    }
    render(ui, &mut d);
}

fn watch(ui: &AppWindow, state: &State, d: &mut Data) {
    let w = &mut d.workspace;
    for b in w.schedule(&d.builds) {
        w.live
            .insert(b.ref_id.clone(), stream(ui, state, b.clone(), false));
    }
    enrich(ui, state, w);
}

fn select(ui: &AppWindow, state: &State, w: &mut Workspace, b: &Build, request: Request) {
    let v = ui.global::<View>();
    let key = &b.ref_id;
    let new = w.detail.as_ref().is_none_or(|s| s.build.ref_id != *key);
    let changed = w.detail.as_ref().is_some_and(|s| {
        s.build.status != b.status
            || s.build.completed != b.completed
            || s.build.created != b.created
    });
    let refresh = changed || matches!(request, Request::Refresh);
    if new || refresh {
        w.live.remove(key);
        v.set_detail(b.name.as_str().into());
        v.set_detail_id(key.rsplit('/').next().unwrap_or(key).into());
        let source = if failed(b) { "Error" } else { "Source" };
        v.set_tabs(strings(&["Info", source, "Logs", "History", "Inspect"]));
        if matches!(v.get_tab().as_str(), "Source" | "Error") {
            v.set_tab(source.into());
        }
        if new {
            w.close(ui);
            w.detail = Some(Selection {
                build: b.clone(),
                ..Default::default()
            });
        } else if let Some(sel) = w.detail.as_mut() {
            let tab = v.get_tab();
            sel.invalidate(b, &tab);
            if tab != "Logs" {
                stages::reset(ui);
            }
            w.pending.remove(key);
            if changed || tab == "History" {
                w.meta.remove(key);
                w.failed.remove(key);
            }
            build_info::clear(ui);
        }
    }
    let tab = v.get_tab();
    let sel = w.detail.as_mut().unwrap();
    let request = if new || changed {
        Request::Open
    } else {
        request
    };
    // Guard both restarting the structured stream and polling plain logs
    // in Stages::open. Explicit refreshes and tab changes still take effect.
    if request.defer_logs(&tab, ui.global::<LogState>().get_scanning()) {
        return;
    }
    if sel.needs_info(&tab, request) {
        w.pending.remove(key);
        load_info(ui, state, sel);
    }
    if sel.needs_steps(&tab, refresh) {
        sel.stream = Some(stream(ui, state, b.clone(), true));
    }
    if tab == "Logs" {
        sel.logs.open(ui, key, !new && active(b), refresh);
    }
}

pub fn open(ui: &AppWindow, state: &State, key: &str, action: &str) {
    let v = ui.global::<View>();
    let tab = {
        let d = state.borrow();
        let Some(b) = d.workspace.find(&d.builds, key) else {
            crate::notice(ui, "Build ID is ambiguous on this builder", true);
            return;
        };
        match action {
            "open" if active(&b) => "Logs",
            "open" => "Info",
            "related" => "History",
            _ => action,
        }
    };
    v.set_detail_key(key.into());
    operations::tab(ui, state, tab);
}

pub fn back(ui: &AppWindow, state: &State) {
    let mut d = state.borrow_mut();
    d.workspace.close(ui);
    d.workspace.older = Default::default();
    watch(ui, state, &mut d);
}

pub fn tab(ui: &AppWindow, state: &State) {
    let mut d = state.borrow_mut();
    let Data {
        workspace: w,
        builds,
        ..
    } = &mut *d;
    let key = ui.global::<View>().get_detail_key();
    if let Some(b) = w.find(builds, &key) {
        select(ui, state, w, &b, Request::Open);
        if ui.global::<View>().get_tab() == "History" {
            history::load(ui, state, &mut d, false);
        } else {
            w.older.cancel();
        }
        watch(ui, state, &mut d);
        history::update(ui, &d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(i: usize) -> Build {
        Build {
            ref_id: format!("builder/node/id{i}"),
            status: "Running".into(),
            ..Default::default()
        }
    }

    #[test]
    fn finished_runs_load_only_the_data_used_by_each_tab() {
        let mut item = Selection::default();
        item.build.status = "Completed".into();
        for tab in ["History", "Inspect", "Logs"] {
            assert!(!item.needs_info(tab, Request::Open));
            assert_eq!(item.needs_steps(tab, false), tab == "Logs");
        }
        for tab in ["Info", "Source", "Error"] {
            assert!(item.needs_info(tab, Request::Open));
            assert_eq!(item.needs_steps(tab, false), tab == "Info");
        }
        item.info = Some(Job::default());
        item.logs.steps = Some(stages::Snapshot::new(BuildSteps::default(), true));
        assert!(!item.needs_info("Source", Request::Open));
        assert!(!item.needs_steps("Logs", false));
        assert!(item.needs_steps("Logs", true));
        item.invalidate(&item.build.clone(), "History");
        assert!(item.needs_info("Info", Request::Refresh));
        assert!(item.needs_steps("Info", false));
    }

    #[test]
    fn selected_logs_reuse_metadata_and_keep_one_live_stream() {
        let builds = [running(0), running(1)];
        let mut ws = Workspace::default();
        let mut item = Selection {
            build: builds[1].clone(),
            ..Default::default()
        };
        assert!(item.needs_steps("Logs", false));
        item.stream = Some(Stream::default());
        assert!(!item.needs_steps("Info", false));
        let cancelled = item.stream.as_ref().unwrap().job.0.clone();
        ws.detail = Some(item);
        assert_eq!(ws.schedule(&builds), [&builds[0]]);
        let (key, _) = ws.next_inspect().unwrap();
        assert_eq!(key, builds[1].ref_id);
        ws.finish_inspect(key.clone(), Some(BuildMeta::default()));
        ws.schedule(&builds);
        assert!(!ws.queue.contains(&key));
        let completed = Build {
            status: "Completed".into(),
            ..builds[1].clone()
        };
        let item = ws.detail.as_mut().unwrap();
        item.invalidate(&completed, "Logs");
        assert!(cancelled.load(Ordering::Acquire));
        assert!(item.needs_steps("Logs", true));
        assert!(!item.needs_info("Logs", Request::Open));
    }

    #[test]
    fn failed_details_can_retry_without_repeating_on_every_poll() {
        let builds = [running(1)];
        let mut ws = Workspace {
            detail: Some(Selection {
                build: builds[0].clone(),
                info: Some(Job::default()),
                ..Default::default()
            }),
            ..Default::default()
        };
        ws.schedule(&builds);
        assert!(ws.next_inspect().is_none());
        let sel = ws.detail.as_mut().unwrap();
        sel.info = None;
        assert!(!sel.needs_info("Info", Request::Poll));
        assert!(sel.needs_info("Info", Request::Open));
        assert!(sel.needs_info("Source", Request::Refresh));
        ws.schedule(&builds);
        assert_eq!(ws.next_inspect().unwrap().0, builds[0].ref_id);
    }

    #[test]
    fn progress_only_invalidates_the_table_when_counters_change() {
        let mut progress = HashMap::new();
        let mut steps = BuildSteps::default();
        steps.steps.push(Default::default());
        assert!(update_progress(&mut progress, "a", &steps));
        steps.elapsed = Some(1.);
        steps.steps[0].lines.push(Default::default());
        assert!(!update_progress(&mut progress, "a", &steps));
        steps.completed += 1;
        assert!(update_progress(&mut progress, "a", &steps));
        steps.cached += 1;
        assert!(update_progress(&mut progress, "a", &steps));
        steps.steps.push(Default::default());
        assert!(update_progress(&mut progress, "a", &steps));
        assert!(update_progress(&mut progress, "b", &steps));
    }

    #[test]
    fn a_slow_search_keeps_the_latest_snapshot_and_reports_progress() {
        let mut stream = Stream::default();
        for completed in 1..=5 {
            let steps = BuildSteps {
                completed,
                ..Default::default()
            };
            *stream.latest.lock().unwrap() = Some(stages::Snapshot::new(steps, true));
            let mut seen = 0;
            assert!(
                stream
                    .take_detail(true, true, |s| seen = s.completed)
                    .is_none()
            );
            assert_eq!(seen, completed);
        }
        assert!(stream.take_detail(true, false, |_| {}).is_none());
        let latest = stream.take_detail(true, false, |_| {}).unwrap();
        assert_eq!(latest.timing.completed, 5);
        assert!(stream.latest.lock().unwrap().is_none());
        *stream.latest.lock().unwrap() = Some(latest);
        assert!(stream.take_detail(true, true, |_| {}).is_none());
        assert!(stream.take_detail(false, false, |_| {}).is_some());
    }

    #[test]
    fn a_search_only_defers_automatic_polls_of_open_logs() {
        assert!(Request::Poll.defer_logs("Logs", true));
        assert!(!Request::Poll.defer_logs("Logs", false));
        assert!(!Request::Poll.defer_logs("Info", true));
        assert!(!Request::Open.defer_logs("Logs", true));
        assert!(!Request::Refresh.defer_logs("Logs", true));
    }

    #[test]
    fn metadata_is_bounded_and_only_the_last_response_requests_an_immediate_render() {
        let builds: Vec<_> = (0..4).map(running).collect();
        let mut w = Workspace::default();
        w.schedule(&builds);
        let (a, _) = w.next_inspect().unwrap();
        let (b, _) = w.next_inspect().unwrap();
        assert_eq!(a, builds[0].ref_id);
        assert_eq!(b, builds[1].ref_id);
        assert!(w.next_inspect().is_none());
        assert!(!w.finish_inspect(b, None));
        assert!(!w.metadata_dirty);
        assert!(!w.finish_inspect(a, Some(BuildMeta::default())));
        assert!(w.metadata_dirty);

        let (c, _) = w.next_inspect().unwrap();
        assert_eq!(c, builds[2].ref_id);
        // A history lookup can discover a collision while a request is queued.
        w.ambiguous.insert(builds[3].ref_id.clone());
        w.schedule(&builds);
        assert!(w.next_inspect().is_none());
        assert!(w.finish_inspect(c, None));
        assert!(w.metadata_dirty);
    }

    #[test]
    fn scheduling_excludes_duplicate_ids_and_open_details_and_caps_live_streams() {
        let mut builds: Vec<_> = (0..8).map(running).collect();
        builds[1].ref_id = "builder/different-node/id0".into();
        let mut w = Workspace {
            detail: Some(Selection {
                build: builds[2].clone(),
                info: Some(Job::default()),
                ..Default::default()
            }),
            ..Default::default()
        };
        w.live.insert(builds[3].ref_id.clone(), Stream::default());
        let live = w.schedule(&builds);
        assert_eq!(live, builds[4..7].iter().collect::<Vec<_>>());
        assert_eq!(w.next_inspect().unwrap().0, builds[3].ref_id);
    }

    #[test]
    fn ambiguous_ids_and_late_workers_are_never_reused() {
        let a = Build {
            ref_id: "default/node1/unique".into(),
            ..Default::default()
        };
        let b = Build {
            ref_id: "default/node2/unique".into(),
            ..Default::default()
        };
        let mut w = Workspace::default();
        assert!(w.find(&[a.clone(), b], &a.ref_id).is_none());
        assert!(w.find(std::slice::from_ref(&a), &a.ref_id).is_some());
        let stop = w.live.entry(a.ref_id.clone()).or_default().job.0.clone();
        w.live.remove(&a.ref_id);
        assert!(stop.load(Ordering::Acquire));
    }
    #[test]
    fn live_counts_cannot_overwrite_completed_inventory() {
        let mut b = Build {
            ref_id: "builder/node/abc".into(),
            status: "Running".into(),
            total_steps: 12,
            completed_steps: 6,
            ..Default::default()
        };
        let mut w = Workspace::default();
        w.progress.insert(b.ref_id.clone(), (5, 12, 1));
        assert_eq!(w.counts(&b), (6, 12, 0));
        w.progress.insert(b.ref_id.clone(), (10, 12, 8));
        assert_eq!(w.counts(&b), (10, 12, 8));
        b.status = "Completed".into();
        b.completed_steps = 12;
        assert_eq!(w.counts(&b), (12, 12, 0));
    }
}
