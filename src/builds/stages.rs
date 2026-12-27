use super::*;
use crate::{
    LogEntry, LogState, StageRow, logs,
    resources::{model, time_label},
};
use slint::{Model, SharedString};

// Prepare text and the longest line off-thread, once per snapshot. Reusing
// the same backing array makes folding independent of the output byte size.
pub(super) struct Snapshot {
    pub timing: BuildSteps,
    headers: Vec<StageRow>,
    rows: Arc<[LogEntry]>,
    longest: SharedString,
}

impl Snapshot {
    pub fn new(mut timing: BuildSteps, detail: bool) -> Self {
        let (headers, rows) = if detail {
            flatten(&timing)
        } else {
            Default::default()
        };
        for v in &mut timing.steps {
            v.lines = Vec::new();
        }
        let longest = rows
            .iter()
            .max_by_key(|e| e.message.chars().count())
            .map(|e| e.message.clone())
            .unwrap_or_default();
        Self {
            timing,
            headers,
            rows: rows.into(),
            longest,
        }
    }
}

pub(super) fn clock(ui: &AppWindow, elapsed: Option<f64>, measured: Option<f64>) {
    let panel = ui.global::<BuildState>();
    panel.set_elapsed(time_label(elapsed).into());
    panel.set_halfway(time_label(elapsed.map(|v| v / 2.)).into());
    panel.set_scale(
        measured
            .zip(elapsed)
            .filter(|(_, t)| *t > 0.)
            .map_or(1., |(m, t)| (m / t).clamp(0., 1.) as f32),
    );
}

#[derive(Default)]
pub(super) struct Stages {
    pub steps: Option<Snapshot>,
    plain: bool,
    unavailable: bool,
    expanded: HashSet<String>,
}

pub fn reset(ui: &AppWindow) {
    let p = ui.global::<BuildState>();
    p.set_available(false);
    p.set_structured(false);
    p.set_stage_rows(Default::default());
    p.set_jump_row(-1);
    ui.global::<LogState>().set_folded(Default::default());
}

pub(super) fn init(ui: &AppWindow, state: &State) {
    let p = ui.global::<BuildState>();
    let weak = ui.as_weak();
    let data = state.clone();
    p.on_mode(move |structured| {
        let Some(ui) = weak.upgrade() else { return };
        let mut d = data.borrow_mut();
        if let Some(sel) = d.workspace.detail.as_mut() {
            sel.logs.plain = !structured;
            sel.logs.display(&ui);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    p.on_restore(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(sel) = data.borrow().workspace.detail.as_ref() {
            ui.global::<LogState>().set_cleared(false);
            sel.logs.display(&ui);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    p.on_toggle(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        let mut d = data.borrow_mut();
        if let Some(sel) = d.workspace.detail.as_mut() {
            let stages = &mut sel.logs;
            if id.is_empty() {
                if stages.expanded.is_empty() {
                    if let Some(s) = stages.steps.as_ref() {
                        stages.expanded.extend(
                            s.headers
                                .iter()
                                .filter(|v| v.children)
                                .map(|v| v.id.to_string()),
                        );
                    }
                } else {
                    stages.expanded.clear();
                }
            } else if !stages.expanded.remove(id.as_str()) {
                stages.expanded.insert(id.to_string());
            }
            stages.display(&ui);
        }
    });
    let weak = ui.as_weak();
    let data = state.clone();
    ui.global::<BuildInfo>().on_jump_step(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(sel) = data.borrow_mut().workspace.detail.as_mut() {
            sel.logs.plain = false;
            sel.logs.expanded.insert(id.to_string());
        }
        operations::tab(&ui, &data, "Logs");
        let panel = ui.global::<BuildState>();
        let logs = ui.global::<LogState>();
        let stages = panel.get_stage_rows();
        if let Some(index) = logs.get_rows().iter().position(|e| {
            e.stage > 0
                && stages
                    .row_data(e.stage as usize - 1)
                    .is_some_and(|s| s.id == id)
        }) {
            panel.set_jump_row(index as i32);
        }
    });
}

impl Stages {
    pub(super) fn loaded(&self) -> bool {
        self.steps.is_some() || self.unavailable
    }

    pub fn apply(&mut self, ui: &AppWindow, result: anyhow::Result<Snapshot>) {
        match result {
            Ok(s) if !s.timing.steps.is_empty() => {
                build_info::timing(ui, &s.timing);
                self.expanded.extend(
                    s.timing
                        .steps
                        .iter()
                        .filter(|v| {
                            v.failed
                                && !self.steps.as_ref().is_some_and(|old| {
                                    old.timing.steps.iter().any(|p| p.id == v.id && p.failed)
                                })
                        })
                        .map(|v| v.id.clone()),
                );
                self.steps = Some(s);
                self.unavailable = false;
            }
            _ if self.unavailable => return,
            _ => {
                if let Some(last) = self.steps.as_mut() {
                    last.timing.notice = "The build stream was interrupted. Showing the last known steps. Refresh or try Plain text.".into();
                } else {
                    self.unavailable = true;
                }
            }
        }
        if ui.global::<View>().get_tab() == "Logs" {
            ui.global::<BuildState>()
                .set_available(self.steps.is_some());
            if !self.plain && !ui.global::<LogState>().get_cleared() {
                self.display(ui);
            }
        }
    }
    pub fn open(&self, ui: &AppWindow, key: &str, poll: bool, force: bool) {
        let changed = logs::activate_build(ui, key);
        let panel = ui.global::<BuildState>();
        panel.set_available(self.steps.is_some());
        let logs = ui.global::<LogState>();
        let refresh = force || (poll && !logs.get_loading());
        if changed || (refresh && !panel.get_structured() && !logs.get_cleared()) {
            self.display(ui);
        }
    }
    fn display(&self, ui: &AppWindow) {
        let panel = ui.global::<BuildState>();
        let logs = ui.global::<LogState>();
        if self.plain || self.unavailable {
            if panel.get_structured() {
                logs::clear(&logs);
            }
            reset(ui);
            panel.set_available(self.steps.is_some());
            logs.invoke_fetch(false);
            return;
        }
        let Some(steps) = &self.steps else {
            logs.set_loading(true);
            return;
        };
        panel.set_structured(true);
        panel.set_expanded(!self.expanded.is_empty());
        clock(ui, steps.timing.elapsed, steps.timing.elapsed);
        let mut headers = steps.headers.clone();
        for h in &mut headers {
            h.expanded = self.expanded.contains(h.id.as_str());
        }
        panel.set_stage_rows(model(headers));
        logs::stages(
            ui,
            steps.rows.clone(),
            steps.longest.clone(),
            &steps.timing.notice,
        );
    }
}

fn flatten(data: &BuildSteps) -> (Vec<StageRow>, Vec<LogEntry>) {
    let mut headers = Vec::with_capacity(data.steps.len());
    let mut rows = vec![];
    for step in &data.steps {
        let start = step
            .offset
            .zip(data.elapsed)
            .filter(|(_, t)| *t > 0.)
            .map_or(-1., |(s, t)| (s / t).clamp(0., 1.));
        let span = step
            .duration
            .zip(data.elapsed)
            .filter(|(_, t)| *t > 0.)
            .map_or(0., |(s, t)| (s / t).clamp(0., 1.));
        let label = if step.failed {
            "FAILED".into()
        } else if step.cached {
            "CACHED".into()
        } else if step.skipped {
            "SKIPPED".into()
        } else if !step.completed && step.duration.is_some() {
            "RUNNING".into()
        } else {
            time_label(step.duration)
        };
        // The status normally sits to the right of the command. Prefix
        // search lets the shared viewer highlight it inline on a match.
        let prefix = if label == "—" {
            String::new()
        } else {
            format!("{label}  ")
        };
        headers.push(StageRow {
            id: step.id.as_str().into(),
            children: !step.lines.is_empty(),
            expanded: false,
            first: rows.len() as i32,
            running: !step.completed && !step.failed && !step.skipped && step.duration.is_some(),
            failed: step.failed,
            cached: step.cached,
            time: label.into(),
            start: start as f32,
            span: span as f32,
        });
        rows.push(LogEntry {
            stage: headers.len() as i32,
            prefix: prefix.into(),
            message: step.title.as_str().into(),
            ..Default::default()
        });
        for line in &step.lines {
            rows.push(LogEntry {
                message: line.text.as_str().into(),
                stream: line.stream.into(),
                stamp: line
                    .duration
                    .map(|v| format!("{v:.1}s"))
                    .unwrap_or_default()
                    .into(),
                ..Default::default()
            });
        }
    }
    (headers, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::build_steps::{Step, StepLine};

    #[test]
    fn folded_snapshot_keeps_searchable_output_and_status() {
        let data = BuildSteps {
            elapsed: Some(4.),
            steps: vec![
                Step {
                    id: "a".into(),
                    title: "COPY . .".into(),
                    cached: true,
                    offset: Some(1.),
                    duration: Some(0.),
                    completed: true,
                    ..Default::default()
                },
                Step {
                    id: "b".into(),
                    title: "RUN test".into(),
                    lines: vec![StepLine {
                        text: "ошибка".into(),
                        stream: "stderr",
                        duration: None,
                    }],
                    failed: true,
                    offset: Some(1.),
                    duration: Some(3.),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (headers, rows) = flatten(&data);
        assert!(!headers[1].expanded && headers[1].children);
        assert_eq!(headers[1].start, 0.25);
        assert_eq!(headers[1].span, 0.75);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].prefix.contains("CACHED"));
        assert!(rows[1].prefix.contains("FAILED"));
        assert_eq!(rows[2].message, "ошибка");
        assert_eq!(rows[2].stage, 0);
        assert_eq!(headers[1].first, 1);
        let prepared = Snapshot::new(data, true);
        assert!(prepared.timing.steps[1].lines.is_empty());
        assert_eq!(prepared.rows.len(), 3);
        assert_eq!(prepared.longest, "RUN test");
    }
}
