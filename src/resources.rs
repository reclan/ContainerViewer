use crate::{AppWindow, Item, Metric, PortLabel, Refresh, View, docker::*};
use chrono::{DateTime, Utc};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::collections::{HashMap, HashSet, VecDeque};

pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}
pub fn strings(items: &[&str]) -> ModelRc<SharedString> {
    model(items.iter().map(|&s| s.into()).collect())
}

#[derive(Default)]
pub struct Data {
    pub engine: Info,
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    pub builds: Vec<Build>,
    pub workspace: crate::builds::Workspace,
    pub stats: HashMap<String, Stats>,
    pub selected: HashSet<String>,
    pub collapsed: HashSet<String>,
    pub selectable: Vec<String>,
    // Only visible rows have a model index. Collapsed Compose children
    // remain selectable through their group or the header.
    pub row_index: HashMap<SharedString, usize>,
    pub groups: HashMap<String, Vec<String>>,
    pub history: VecDeque<[f64; 3]>,
    pub request: u64,
    pub engine_request: Option<u64>,
    pub volume_preview: bool,
    pub volume_scan: Option<u64>,
    pub initial_inspector_shown: bool,
    pub measuring: bool,
    pub stats_error: String,
}

pub fn bytes(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["B", "kB", "MB", "GB", "TB", "PB", "EB"] {
        if value < 1000. {
            return if value < 10. && unit != "B" {
                format!("{value:.2} {unit}")
            } else if value < 100. && unit != "B" {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.0} {unit}")
            };
        }
        value /= 1000.;
    }
    unreachable!()
}

fn compact_size(size: u64) -> String {
    let value = bytes(size);
    if let Some((num, unit)) = value.split_once(' ')
        && num.contains('.')
    {
        format!("{} {unit}", num.trim_end_matches('0').trim_end_matches('.'))
    } else {
        value
    }
}

// Docker often reports the same public port for the IPv4 and IPv6 wildcard
// addresses. Render one label and retain the exact target of each link.
fn port_labels(ports: &[Port], local_running: bool) -> (String, Vec<PortLabel>) {
    let mut seen = HashSet::new();
    let mut text = String::new();
    let mut links = Vec::new();
    for port in ports {
        let label = port.label();
        if !seen.insert(label.clone()) {
            continue;
        }
        if !text.is_empty() {
            text.push_str(", ");
        }
        // Only IP literals, port numbers and protocol names appear in this ASCII column.
        if local_running && port.public != 0 && port.protocol == "tcp" {
            links.push(PortLabel {
                offset: text.len() as i32,
                length: label.len() as i32,
                binding: port.binding().into(),
            });
        }
        text.push_str(&label);
    }
    if text.is_empty() {
        text.push('—');
    }
    (text, links)
}

fn compact_memory(bytes: u64) -> String {
    if bytes == 0 {
        return "0M".into();
    }
    if bytes < 1 << 20 {
        return format!("{}K", bytes.div_ceil(1 << 10));
    }
    if bytes >= 10 << 30 {
        return format!("{:.1}G", bytes as f64 / (1u64 << 30) as f64);
    }
    format!("{}M", bytes >> 20)
}

fn elapsed(s: i64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d", s / 86400),
    }
}

fn age(t: &str, suffix: &str) -> String {
    let Ok(t) = DateTime::parse_from_rfc3339(t) else {
        return "—".into();
    };
    let seconds = (Utc::now() - t.to_utc()).num_seconds().max(0);
    let span = if (3600..86400).contains(&seconds) {
        format!("{}h", seconds / 3600)
    } else {
        elapsed(seconds)
    };
    format!("{span}{suffix}")
}

fn calendar_date(timestamp: &str) -> String {
    DateTime::parse_from_rfc3339(timestamp)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|_| "—".into())
}

pub fn cache_percent(cached: usize, total: usize) -> Option<f64> {
    (total > 0 && cached <= total).then(|| 100.0 * cached as f64 / total as f64)
}

fn build_time(seconds: i64) -> String {
    if (60..3600).contains(&seconds) {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        elapsed(seconds)
    }
}

pub fn duration(b: &Build, meta: Option<&build_details::BuildMeta>) -> Option<f64> {
    if !crate::builds::active(b)
        && let Some(ns) = meta.and_then(|m| m.duration_ns)
    {
        return Some(ns as f64 / 1e9);
    }
    let start = DateTime::parse_from_rfc3339(&b.created).ok()?;
    let end = if crate::builds::active(b) {
        Utc::now()
    } else {
        DateTime::parse_from_rfc3339(&b.completed).ok()?.to_utc()
    };
    let ms = (end - start.to_utc()).num_milliseconds();
    (ms >= 0).then_some(ms as f64 / 1000.)
}
pub fn time_label(t: Option<f64>) -> String {
    match t {
        None => "—".into(),
        Some(t) if t < 60. => format!("{t:.1}s"),
        Some(t) => build_time(t.round() as i64),
    }
}
pub fn build_tone(b: &Build) -> i32 {
    status_tone(&b.status)
}
pub fn status_tone(status: &str) -> i32 {
    match status.to_ascii_lowercase().as_str() {
        "completed" | "succeeded" => 1,
        "running" => 2,
        "failed" | "error" => 3,
        _ => 0,
    }
}
pub fn short(s: &str) -> String {
    s.strip_prefix("sha256:")
        .unwrap_or(s)
        .chars()
        .take(12)
        .collect()
}
pub fn image_ref(i: &Image) -> String {
    if !matches!(i.repository.as_str(), "" | "<none>") {
        if !matches!(i.tag.as_str(), "" | "<none>") {
            return format!("{}:{}", i.repository, i.tag);
        }
        if !matches!(i.digest.as_str(), "" | "<none>") {
            return format!("{}@{}", i.repository, i.digest);
        }
    }
    i.id.clone()
}

// Tags are separate deletion targets, but the size belongs to the underlying image.
fn image_usage(images: &[Image]) -> (String, f32) {
    let mut seen = HashSet::new();
    let (mut used, mut total) = (0u64, 0u64);
    for image in images {
        if seen.insert(image.id.strip_prefix("sha256:").unwrap_or(&image.id)) {
            total = total.saturating_add(image.size);
            if image.containers > 0 {
                used = used.saturating_add(image.size);
            }
        }
    }
    let count = seen.len();
    let unit = if count == 1 { "image" } else { "images" };
    (
        format!(
            "{} / {} in use  ·  {count} {unit}",
            bytes(used),
            bytes(total)
        ),
        used as f32 / total.max(1) as f32,
    )
}

fn volume_usage(volumes: &[Volume]) -> (String, f32) {
    let total = volumes.len();
    let used = volumes
        .iter()
        .filter(|v| matches!(v.links, Some(1..)))
        .count();
    let unknown = volumes.iter().filter(|v| v.links.is_none()).count();
    let unused = total - used - unknown;
    let suffix = if unknown > 0 {
        format!("  ·  {unknown} unknown")
    } else {
        String::new()
    };
    let unit = if total == 1 { "volume" } else { "volumes" };
    (
        format!("{used} of {total} {unit} in use  ·  {unused} unused{suffix}"),
        used as f32 / total.max(1) as f32,
    )
}

fn title(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

fn matches(q: &str, fields: &[&str]) -> bool {
    q.is_empty() || fields.iter().any(|s| s.to_lowercase().contains(q))
}

pub(crate) fn sparkline(vals: &[f64], color: &str) -> slint::Image {
    if vals.is_empty() {
        return Default::default();
    }
    // Keep a zero baseline so small changes do not fill the entire graph.
    let peak = vals.iter().copied().fold(1.0, f64::max);
    let points = vals
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = 51.0 * i as f64 / (vals.len() - 1).max(1) as f64;
            let y = 15.0 - v * 14.0 / peak;
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    let line = if vals.len() == 1 {
        format!(
            r#"<circle cx="1" cy="{}" r="1" fill="{color}"/>"#,
            15.0 - vals[0] * 14.0 / peak
        )
    } else {
        format!(
            r#"<polyline points="{points}" fill="none" stroke="{color}" stroke-width="1.5" stroke-linejoin="round" stroke-linecap="round"/>"#
        )
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="52" height="16" viewBox="0 0 52 16">{line}</svg>"#
    );
    slint::Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

pub fn page_config(view: &View<'_>) {
    let (cols, filters): (&[&str], &[&str]) = match view.get_page() {
        0 => (
            &["Name", "State", "Image", "Ports", "CPU", "Mem"],
            &["All", "Running", "Paused", "Exited"],
        ),
        1 => (
            &[
                "Repository",
                "Status",
                "Tag",
                "Size",
                "In use by",
                "Age",
                "Image ID",
            ],
            &["All", "In use", "Unused", "Dangling"],
        ),
        3 => (
            &[
                "Volume Name",
                "Status",
                "Driver",
                "Size",
                "Mounted By",
                "Created",
            ],
            &["All", "In use", "Unused"],
        ),
        4 => (
            &[
                "Name / Target",
                "Status",
                "Builder",
                "Time",
                "Steps",
                "Platform",
                "Build ID",
            ],
            &["All", "Active", "Failed", "Succeeded"],
        ),
        _ => (&[], &[]),
    };
    view.set_headings(strings(cols));
    view.set_filters(strings(filters));
}

impl Data {
    // A forced update during docker info invalidates that response. Keep just
    // the latest request and run it once the in-flight command has returned.
    // Navigation and periodic refreshes share any pending request.
    pub fn request_engine(&mut self, reason: Refresh) -> bool {
        let idle = self.engine_request.is_none();
        if idle || reason == Refresh::Reload {
            self.engine_request = Some(self.request);
        }
        idle
    }

    // Keep sort order stable while a new disk report is pending. Names can
    // be reused, so only carry a size over for the same known creation date.
    pub fn keep_volume_sizes(&self, inventory: &mut [Volume]) {
        let old: HashMap<_, _> = self.volumes.iter().map(|v| (&v.name, v)).collect();
        for v in inventory {
            if !v.created.is_empty()
                && let Some(previous) = old.get(&v.name)
                && previous.same_volume(v)
            {
                v.size = previous.size;
            }
        }
    }

    pub fn replace_volumes(&mut self, volumes: Vec<Volume>) {
        // A preview and its mount results come from one inspection. A user
        // can check rows while that inspection finishes. Later refreshes must
        // still drop the selection if deletion eligibility changes.
        let completing_preview = std::mem::take(&mut self.volume_preview);
        if !self.selected.is_empty() {
            let previous: HashMap<_, _> = self.volumes.iter().map(|v| (&v.name, v)).collect();
            let current: HashMap<_, _> = volumes.iter().map(|v| (&v.name, v)).collect();
            self.selected.retain(|name| {
                previous
                    .get(name)
                    .zip(current.get(name))
                    .is_some_and(|(old, new)| {
                        old.same_volume(new)
                            && (completing_preview
                                || old.batch_removable() == new.batch_removable())
                    })
            });
        }
        self.volumes = volumes;
    }

    pub fn replace_images(&mut self, mut images: Vec<Image>) {
        // The same tag can appear on more than one digest row. Give each
        // command target one checkbox and never follow a tag to a new ID.
        let mut seen = HashSet::new();
        images.retain(|image| seen.insert(image_ref(image)));
        if !self.selected.is_empty() {
            let previous: HashMap<_, _> =
                self.images.iter().map(|i| (image_ref(i), &i.id)).collect();
            self.selected.retain(|key| seen.contains(key));
            for image in &images {
                let key = image_ref(image);
                if previous.get(&key).copied() != Some(&image.id) {
                    self.selected.remove(&key);
                }
            }
        }
        self.images = images;
    }

    pub fn metrics(&mut self, ui: &AppWindow, record: bool) {
        let view = ui.global::<View>();
        let cpu = self.stats.values().fold(0.0, |total, s| total + s.cpu);
        let ram = self.stats.values().map(|s| s.memory).sum::<u64>();
        let rx = self.stats.values().map(|s| s.net_in).sum::<u64>();
        let tx = self.stats.values().map(|s| s.net_out).sum::<u64>();
        if record {
            if self.history.len() == 32 {
                self.history.pop_front();
            }
            self.history.push_back([cpu, ram as f64, (rx + tx) as f64]);
        }
        let metrics = [
            (
                "CPU",
                format!("{cpu:.1}%"),
                if self.engine.cpus == 0 {
                    "CPU count unavailable".into()
                } else {
                    format!("{} cores", self.engine.cpus)
                },
                "#3b82f6",
            ),
            (
                "MEM",
                format!("{:.2} GiB", ram as f64 / (1u64 << 30) as f64),
                if self.engine.memory == 0 {
                    "Memory limit unavailable".into()
                } else {
                    format!("of {}", bytes(self.engine.memory))
                },
                "#10b981",
            ),
            (
                "NET",
                bytes(rx + tx),
                format!("↓ {}  ↑ {}", bytes(rx), bytes(tx)),
                "#12b397",
            ),
        ];
        view.set_metrics(model(
            metrics
                .into_iter()
                .enumerate()
                .map(|(i, (title, value, detail, ink))| Metric {
                    title: title.into(),
                    value: value.into(),
                    detail: detail.into(),
                    graph: sparkline(&self.history.iter().map(|v| v[i]).collect::<Vec<_>>(), ink),
                })
                .collect(),
        ));
    }

    pub fn ids(&self, key: &str) -> Vec<String> {
        if key.is_empty() {
            self.selectable
                .iter()
                .filter(|k| self.selected.contains(*k))
                .cloned()
                .collect()
        } else {
            self.groups
                .get(key)
                .cloned()
                .unwrap_or_else(|| vec![key.to_owned()])
        }
    }

    fn update_selection(&mut self, rows: &mut [Item]) {
        self.selectable = rows
            .iter()
            .filter(|row| !row.selection_disabled)
            .map(|row| row.key.to_string())
            .collect();
        let selectable: HashSet<_> = self.selectable.iter().collect();
        self.selected.retain(|id| selectable.contains(id));
        for row in rows {
            row.selected = self.selected.contains(row.key.as_str());
        }
    }

    fn toggle_select(&mut self, key: &str) {
        let ids = if key.is_empty() {
            self.selectable.clone()
        } else {
            self.ids(key)
        };
        let undo = ids.iter().all(|k| self.selected.contains(k));
        for id in ids {
            if undo {
                self.selected.remove(&id);
            } else {
                self.selected.insert(id);
            }
        }
    }

    pub fn select(&mut self, view: &View<'_>, key: Option<&str>) {
        let (used, unverified) = self.select_rows(&view.get_rows(), key);
        if view.get_usage_page() {
            view.set_selected_in_use(view.get_selected_in_use() + used);
            view.set_selected_unverified(view.get_selected_unverified() + unverified);
        }
        self.selection_summary(view);
    }

    // Checkbox changes never affect ordering or filters. Update the existing
    // model and return the change in skipped targets for the deletion toolbar.
    fn select_rows(&mut self, rows: &ModelRc<Item>, key: Option<&str>) -> (i32, i32) {
        let single = key.filter(|k| !k.is_empty());
        if let Some(k) = single
            && !self.row_index.contains_key(k)
        {
            // Stale menu action, filtered row, or disabled build.
            return (0, 0);
        }
        match key {
            Some(key) => self.toggle_select(key),
            None => self.selected.clear(),
        }

        let mut delta = (0, 0);
        let mut patch = |i: usize| {
            let Some(mut row) = rows.row_data(i) else {
                return;
            };
            let (selected, partial) = if let Some(children) = self.groups.get(row.key.as_str()) {
                let count = children
                    .iter()
                    .filter(|k| self.selected.contains(*k))
                    .count();
                (count == children.len(), count > 0 && count < children.len())
            } else {
                (self.selected.contains(row.key.as_str()), false)
            };
            if (row.selected, row.partial) == (selected, partial) {
                return;
            }
            let change = i32::from(selected) - i32::from(row.selected);
            delta.0 += change * i32::from(row.tone == 1);
            delta.1 += change * i32::from(row.unverified);
            row.selected = selected;
            row.partial = partial;
            rows.set_row_data(i, row);
        };
        if let Some(key) = single {
            patch(self.row_index[key]);
            if let Some(children) = self.groups.get(key) {
                for child in children {
                    if let Some(&i) = self.row_index.get(child.as_str()) {
                        patch(i);
                    }
                }
            } else if let Some((parent, _)) = self
                .groups
                .iter()
                .find(|(_, children)| children.iter().any(|id| id == key))
            {
                patch(self.row_index[parent.as_str()]);
            }
        } else {
            for &i in self.row_index.values() {
                patch(i);
            }
        }
        delta
    }

    fn selection_summary(&self, view: &View<'_>) {
        if view.get_page() == 0 {
            self.update_commands(view);
        }
        view.set_selected(self.selected.len() as i32);
        view.set_all_selected(
            !self.selected.is_empty() && self.selectable.len() == self.selected.len(),
        );
    }

    pub fn update_commands(&self, view: &View<'_>) {
        let key = view.get_detail_key();
        let targets = self.containers.iter().filter(|c| {
            if self.selected.is_empty() {
                key == c.id.as_str() && self.selectable.contains(&c.id)
            } else {
                self.selected.contains(&c.id)
            }
        });
        let mut start = false;
        let mut stop = false;
        for c in targets {
            start |= matches!(c.state.as_str(), "exited" | "created" | "paused");
            stop |= matches!(c.state.as_str(), "running" | "paused" | "restarting");
        }
        view.set_can_start(start);
        view.set_can_stop(stop);
        view.set_can_restart(start || stop);
    }

    pub fn render(&mut self, ui: &AppWindow) {
        let view = ui.global::<View>();
        let (page, filter, sort) = (view.get_page(), view.get_filter(), view.get_sort_column());
        let query = view.get_query().trim().to_lowercase();
        if page == 0 || page == 2 {
            let running = self
                .containers
                .iter()
                .filter(|c| c.state == "running")
                .count();
            view.set_summary(
                format!("{} containers ({running} running)", self.containers.len()).into(),
            );
        }
        let total = match page {
            0 | 2 => self.containers.len(),
            1 => self.images.len(),
            3 => self.volumes.len(),
            4 => self.builds.len(),
            _ => 0,
        };
        view.set_count(total as i32);
        if page == 2 || page == 5 {
            return;
        }
        self.groups.clear();
        let mut rows = Vec::new();
        let mut order = HashMap::<String, f64>::new();
        let mut add = |item: Item, number: f64| {
            order.insert(item.key.to_string(), number);
            rows.push(item);
        };
        if page == 0 {
            for c in &self.containers {
                let running = c.state == "running";
                let paused = c.state == "paused";
                let ports = c
                    .ports
                    .iter()
                    .map(Port::binding)
                    .collect::<Vec<_>>()
                    .join("\n");
                if !(match filter {
                    1 => running,
                    2 => paused,
                    3 => !running && !paused,
                    _ => true,
                }) || !matches(
                    &query,
                    &[&c.name, &c.id, &c.image, &c.project, &c.service, &ports],
                ) {
                    continue;
                }
                let stats = self.stats.get(&c.id);
                let port = c.published_tcp();
                let (port_text, labels) = port_labels(
                    &c.ports,
                    running && crate::docker::local_endpoint(&self.engine.endpoint),
                );
                let cpu = stats.map_or(0., |s| s.cpu);
                let ram = stats.map_or(0, |s| s.memory);
                add(
                    Item {
                        key: c.id.as_str().into(),
                        name: c.name.as_str().into(),
                        subtitle: short(&c.id).into(),
                        status: if running && !c.health.is_empty() {
                            title(&c.health).into()
                        } else if c.state == "exited"
                            && let Some(code) = c.exit_code
                        {
                            format!("Exited ({code})").into()
                        } else {
                            title(&c.state).into()
                        },
                        tone: if running && c.health == "unhealthy" {
                            3
                        } else if running {
                            1
                        } else if paused {
                            2
                        } else {
                            0
                        },
                        info: c.image.as_str().into(),
                        extra: port_text.into(),
                        ports: model(labels),
                        hint: ports.into(),
                        value: stats
                            .map(|_| format!("{cpu:.1}%"))
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        last: stats
                            .map(|_| compact_memory(ram))
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        running,
                        paused,
                        ..Default::default()
                    },
                    match sort {
                        3 => port.map_or(0., |p| p.public as f64),
                        4 => cpu,
                        _ => ram as f64,
                    },
                );
            }
        } else if page == 1 {
            let (label, ratio) = image_usage(&self.images);
            view.set_usage_summary(label.into());
            view.set_usage_summary_ratio(ratio);
            for i in &self.images {
                let used = i.containers > 0;
                let dangling = i.tag == "<none>" && i.repository == "<none>";
                if !(match filter {
                    1 => used,
                    2 => !used,
                    3 => dangling,
                    _ => true,
                }) || !matches(
                    &query,
                    &[&i.id, &i.tag, &i.repository, &image_ref(i), &i.digest],
                ) {
                    continue;
                }
                add(
                    Item {
                        key: image_ref(i).into(),
                        name: i.repository.as_str().into(),
                        subtitle: short(&i.id).into(),
                        status: if used {
                            "In use"
                        } else if dangling {
                            "Dangling"
                        } else {
                            "Unused"
                        }
                        .into(),
                        tone: if used { 1 } else { 0 },
                        hint: match i.containers {
                            0 => "No containers use this image".into(),
                            1 => "In use by 1 container".into(),
                            n => format!("In use by {n} containers").into(),
                        },
                        info: i.tag.as_str().into(),
                        extra: bytes(i.size).into(),
                        value: i.containers.to_string().into(),
                        last: age(&i.created, "").into(),
                        ..Default::default()
                    },
                    numeric(sort, i.size, i.containers, &i.created),
                );
            }
        } else if page == 3 {
            let (label, ratio) = if self.volume_preview {
                ("Checking volume usage…".into(), 0.)
            } else {
                volume_usage(&self.volumes)
            };
            view.set_usage_summary(label.into());
            view.set_usage_summary_ratio(ratio);
            for v in &self.volumes {
                let (status, tone) = match v.links {
                    None if self.volume_preview => ("Checking…", 2),
                    None => ("Unknown", 2),
                    Some(0) => ("Unused", 0),
                    Some(_) => ("In use", 1),
                };
                if (filter == 1 && tone != 1)
                    || (filter == 2 && tone != 0)
                    || !matches(&query, &[&v.name, &v.project, &v.driver, &v.mounted_by])
                {
                    continue;
                }
                add(
                    Item {
                        key: v.name.as_str().into(),
                        name: v.name.as_str().into(),
                        unverified: tone != 1 && !v.batch_removable(),
                        subtitle: v.project.as_str().into(),
                        status: status.into(),
                        tone,
                        hint: match v.links {
                            None if self.volume_preview => "Checking container mounts…".into(),
                            None => "Could not verify volume usage. Deletion disabled.".into(),
                            Some(0) if v.created.is_empty() => {
                                "Unused. Creation date unavailable, so bulk deletion is disabled."
                                    .into()
                            }
                            Some(0) => "No containers use this volume".into(),
                            _ if !v.mounted_by.is_empty() => {
                                format!("Mounted by {}", v.mounted_by).into()
                            }
                            Some(1) => "In use by 1 container".into(),
                            Some(n) => format!("In use by {n} containers").into(),
                        },
                        info: v.driver.as_str().into(),
                        extra: v
                            .size
                            .map(compact_size)
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        value: match v.links {
                            None if self.volume_preview => "—".into(),
                            None => "Unknown".into(),
                            Some(0) => "— (unused)".into(),
                            Some(n) if v.mounted_by.is_empty() => format!("{n} linked").into(),
                            _ => v.mounted_by.as_str().into(),
                        },
                        last: calendar_date(&v.created).into(),
                        ..Default::default()
                    },
                    numeric(
                        sort,
                        v.size.unwrap_or_default(),
                        v.links.unwrap_or_default(),
                        &v.created,
                    ),
                );
            }
        } else if page == 4 {
            let removable = removable_builds(&self.builds);
            let panel = ui.global::<crate::BuildState>();
            self.workspace.filters(ui, &self.builds);
            let arch = panel.get_platform();
            let builder = panel.get_builder();
            let mut counts = [0; 4];
            for b in &self.builds {
                let tone = build_tone(b);
                let meta = self.workspace.metadata(b);
                let platforms = meta.map(|m| m.platforms.as_slice()).unwrap_or_default();
                let platform = if platforms.is_empty() {
                    "—".into()
                } else {
                    platforms.join(", ")
                };
                let name = b.ref_id.split_once('/').map_or("—", |p| p.0);
                let target = meta.map_or("", |m| m.target.as_str());
                let group = match tone {
                    1 => 3,
                    2 => 1,
                    3 => 2,
                    _ => 0,
                };
                if (!builder.is_empty() && name != builder.as_str())
                    || (!arch.is_empty() && !platforms.iter().any(|p| p == arch.as_str()))
                    || !matches(
                        &query,
                        &[
                            &b.name,
                            &b.ref_id,
                            &b.status,
                            &platform,
                            target,
                            if tone == 1 { "Succeeded" } else { "" },
                        ],
                    )
                {
                    continue;
                }
                counts[0] += 1;
                if group != 0 {
                    counts[group] += 1;
                }
                if filter != 0 && filter != group as i32 {
                    continue;
                }
                let (done, total, cached) = self.workspace.counts(b);
                let elapsed = duration(b, meta);
                let progress = if total > 0 {
                    (done as f64 / total as f64).min(1.)
                } else {
                    -1.
                };
                let title = if !target.is_empty() && !b.name.ends_with(&format!("({target})")) {
                    format!("{} ({target})", b.name)
                } else {
                    b.name.clone()
                };
                add(
                    Item {
                        key: b.ref_id.as_str().into(),
                        selection_disabled: self.workspace.ambiguous.contains(&b.ref_id)
                            || !removable.contains_key(b.ref_id.as_str()),
                        name: title.into(),
                        subtitle: b
                            .ref_id
                            .rsplit('/')
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(8)
                            .collect::<String>()
                            .into(),
                        status: b.status.as_str().into(),
                        tone,
                        info: name.into(),
                        extra: time_label(elapsed).into(),
                        value: if total == 0 {
                            "—".into()
                        } else {
                            format!("{done}/{total}").into()
                        },
                        progress: progress as f32,
                        hint: format!(
                            "{done} completed · {cached} cached · {} · {}",
                            b.status,
                            age(&b.created, " ago")
                        )
                        .into(),
                        platform: platform.into(),
                        ..Default::default()
                    },
                    if sort == 4 {
                        progress
                    } else {
                        elapsed.unwrap_or(-1.)
                    },
                );
            }
            panel.set_counts(model(counts.to_vec()));
        }
        if sort >= 0 {
            let desc = view.get_desc();
            rows.sort_by(|a, b| {
                let ordering = match sort {
                    0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    1 => a.status.cmp(&b.status),
                    2 => a.info.cmp(&b.info),
                    6 => a.subtitle.cmp(&b.subtitle),
                    5 if page == 4 => a.platform.cmp(&b.platform),
                    4 if page == 3 => a.value.cmp(&b.value),
                    _ => order[a.key.as_str()].total_cmp(&order[b.key.as_str()]),
                };
                if desc { ordering.reverse() } else { ordering }
            });
        }
        if page == 4 {
            let (live, past): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.tone == 2);
            rows = Vec::new();
            for (key, title, items) in [
                ("build:active", "Active builds", live),
                ("build:history", "Build history", past),
            ] {
                if items.is_empty() {
                    continue;
                }
                let expanded = !self.collapsed.contains(key);
                rows.push(Item {
                    key: key.into(),
                    name: title.into(),
                    subtitle: items.len().to_string().into(),
                    group: true,
                    expanded,
                    selection_disabled: true,
                    ..Default::default()
                });
                if expanded {
                    rows.extend(items);
                }
            }
        }
        self.update_selection(&mut rows);
        view.set_selectable_count(self.selectable.len() as i32);
        self.selection_summary(&view);
        if view.get_usage_page() {
            view.set_selected_in_use(
                rows.iter().filter(|r| r.selected && r.tone == 1).count() as i32
            );
            view.set_selected_unverified(
                rows.iter().filter(|r| r.selected && r.unverified).count() as i32,
            );
        }
        if page == 0 && view.get_grouped() {
            rows = self.group_containers(rows, sort, view.get_desc());
        }
        self.index_rows(&rows);
        let current = view.get_rows();
        if current.row_count() != rows.len()
            || current
                .iter()
                .zip(&rows)
                .any(|(old, new)| old.key != new.key)
        {
            view.set_rows(model(rows));
        } else {
            // Metadata and progress can change several times per second.
            for (i, (previous, mut row)) in current.iter().zip(rows).enumerate() {
                // Slint compares nested models by identity, including the
                // port labels of an otherwise unchanged container.
                if page == 0 && previous.ports.iter().eq(row.ports.iter()) {
                    row.ports = previous.ports.clone();
                }
                if previous != row {
                    current.set_row_data(i, row);
                }
            }
        }
    }

    fn index_rows(&mut self, rows: &[Item]) {
        self.row_index = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.selection_disabled)
            .map(|(i, row)| (row.key.clone(), i))
            .collect();
    }

    // The input contains only filtered, sorted containers. Keep their order within
    // projects and include collapsed children in project actions and selection.
    fn group_containers(&mut self, rows: Vec<Item>, sort: i32, desc: bool) -> Vec<Item> {
        let projects: HashMap<_, _> = self
            .containers
            .iter()
            .filter(|c| !c.project.is_empty())
            .map(|c| (c.id.as_str(), c.project.as_str()))
            .collect();
        if projects.is_empty() {
            return rows;
        }
        let mut roots = Vec::new();
        let mut members = HashMap::<&str, Vec<Item>>::new();
        for mut row in rows {
            let Some(&project) = projects.get(row.key.as_str()) else {
                roots.push(row);
                continue;
            };
            let children = members.entry(project).or_insert_with(|| {
                roots.push(Item {
                    name: project.into(),
                    group: true,
                    ..Default::default()
                });
                Vec::new()
            });
            row.child = true;
            children.push(row);
        }
        // A project's name may sort differently from its first matching child.
        if sort == 0 {
            roots.sort_by(|a, b| {
                let order = a.name.to_lowercase().cmp(&b.name.to_lowercase());
                if desc { order.reverse() } else { order }
            });
        }
        let mut grouped = Vec::new();
        for root in roots {
            if !root.group {
                grouped.push(root);
                continue;
            }
            let mut children = members.remove(root.name.as_str()).unwrap();
            let key = format!("project:{}", root.name);
            let expanded = !self.collapsed.contains(&key);
            self.groups.insert(
                key.clone(),
                children.iter().map(|r| r.key.to_string()).collect(),
            );
            let total = children.len();
            let selected = children.iter().filter(|r| r.selected).count();
            let running = children.iter().filter(|r| r.running).count();
            let paused = children.iter().filter(|r| r.paused).count();
            let tone = if running == total {
                1
            } else if paused == total {
                2
            } else if running + paused == 0 {
                0
            } else {
                4
            };
            let stats = children
                .iter()
                .filter_map(|r| self.stats.get(r.key.as_str()));
            let cpu = stats.clone().map(|s| s.cpu).sum::<f64>();
            let mem = stats.map(|s| s.memory).sum::<u64>();
            let noun = if total == 1 {
                "container"
            } else {
                "containers"
            };
            grouped.push(Item {
                key: key.into(),
                subtitle: format!("({total})").into(),
                selected: selected == total,
                partial: selected > 0 && selected < total,
                running: running > 0,
                paused: paused > 0,
                expanded,
                status: format!("{running}/{total} up").into(),
                hint: format!("{running} of {total} {noun} running").into(),
                tone,
                info: "Compose".into(),
                value: format!("{cpu:.1}%").into(),
                last: bytes(mem).into(),
                ..root
            });
            if expanded {
                grouped.append(&mut children);
            }
        }
        grouped
    }
}

fn numeric(sort: i32, size: u64, count: usize, t: &str) -> f64 {
    match sort {
        3 => size as f64,
        4 => count as f64,
        _ => DateTime::parse_from_rfc3339(t)
            .map(|t| t.timestamp() as f64)
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_selection_follows_filtered_refs_and_excludes_disabled_rows() {
        let mut data = Data::default();
        let mut rows = [
            row("builder/node/a", "Completed", false),
            row("builder/node/b", "Running", false),
            row("builder/node/c", "Error", false),
        ];
        rows[1].selection_disabled = true;
        data.update_selection(&mut rows);
        data.toggle_select("builder/node/a");
        data.update_selection(&mut rows);
        assert!(rows[0].selected && !rows[1].selected && !rows[2].selected);
        data.toggle_select("");
        data.update_selection(&mut rows);
        assert_eq!(data.ids(""), ["builder/node/a", "builder/node/c"]);
        assert!(!rows[1].selected);
        rows.reverse();
        data.update_selection(&mut rows);
        assert_eq!(data.ids(""), ["builder/node/c", "builder/node/a"]);
        data.update_selection(&mut rows[..2]);
        assert_eq!(data.ids(""), ["builder/node/c"]);
        data.toggle_select("");
        assert!(data.selected.is_empty());
        data.toggle_select("");
        rows[0].selection_disabled = true;
        data.update_selection(&mut rows);
        assert!(data.selected.is_empty());
    }

    #[test]
    fn pending_disk_report_keeps_sizes_only_for_identical_volumes() {
        let volume = |name: &str, created: &str| Volume {
            name: name.into(),
            created: created.into(),
            ..Default::default()
        };
        let mut data = Data {
            volumes: vec![
                volume("db", "old"),
                volume("temporary", ""),
                volume("data", "today"),
            ],
            ..Default::default()
        };
        for v in &mut data.volumes {
            v.size = Some(300);
        }
        let mut fresh = [
            volume("data", "today"),
            volume("db", "new"),
            volume("temporary", ""),
        ];
        data.keep_volume_sizes(&mut fresh);
        assert_eq!(fresh.map(|v| v.size), [Some(300), None, None]);
    }

    #[test]
    fn forced_engine_refresh_supersedes_a_pending_poll_once() {
        let mut data = Data::default();
        assert!(data.request_engine(Refresh::Reload));
        data.request = 1;
        assert!(!data.request_engine(Refresh::Periodic));
        assert!(!data.request_engine(Refresh::Navigate));
        assert_eq!(data.engine_request, Some(0));
        assert!(!data.request_engine(Refresh::Reload));
        data.request = 2;
        assert!(!data.request_engine(Refresh::Reload));
        assert_eq!(data.engine_request.take(), Some(2));
        assert!(data.request_engine(Refresh::Periodic));
        assert_eq!(data.engine_request, Some(2));
    }

    #[test]
    fn selections_survive_only_the_matching_volume_preview() {
        let volume = |name: &str, created: &str, links| Volume {
            name: name.into(),
            created: created.into(),
            links,
            ..Default::default()
        };
        let mut data = Data {
            volume_preview: true,
            volumes: vec![
                volume("free", "today", None),
                volume("busy", "today", None),
                volume("new", "yesterday", None),
            ],
            selectable: vec!["free".into(), "busy".into(), "new".into()],
            ..Data::default()
        };
        data.toggle_select("");
        assert!(data.volumes.iter().all(|v| !v.batch_removable()));
        data.replace_volumes(vec![
            volume("free", "today", Some(0)),
            volume("busy", "today", Some(1)),
            volume("new", "today", Some(0)),
        ]);
        assert_eq!(data.ids(""), ["free", "busy"]);
        assert!(!data.volume_preview);
        data.replace_volumes(vec![volume("busy", "today", Some(0))]);
        assert!(data.selected.is_empty());
    }

    #[test]
    fn volume_usage_counts_volumes_and_selection_tracks_identity() {
        let mut free = Volume {
            name: "cache".into(),
            links: Some(0),
            created: "original".into(),
            ..Default::default()
        };
        let busy = Volume {
            name: "db".into(),
            links: Some(2),
            ..Default::default()
        };
        let mut data = Data::default();
        assert_eq!(volume_usage(&[]).1, 0.);
        data.replace_volumes(vec![free.clone(), busy]);
        assert_eq!(
            volume_usage(&data.volumes),
            ("1 of 2 volumes in use  ·  1 unused".into(), 0.5)
        );
        data.selectable = vec!["cache".into(), "db".into()];
        data.toggle_select("");
        assert_eq!(data.ids(""), ["cache", "db"]);
        free.size = Some(200);
        data.replace_volumes(vec![free.clone()]);
        assert_eq!(data.ids(""), ["cache"]);
        free.links = Some(1);
        data.replace_volumes(vec![free.clone()]);
        assert!(data.selected.is_empty());
        data.selected.insert("cache".into());
        free.links = Some(0);
        data.replace_volumes(vec![free.clone()]);
        assert!(data.selected.is_empty());
        data.selected.insert("cache".into());
        free.created = "replacement".into();
        data.replace_volumes(vec![free]);
        assert!(data.selected.is_empty());
    }

    #[test]
    fn image_usage_counts_ids_once_and_selection_tracks_each_reference() {
        let image = |id: &str, tag: &str, containers| Image {
            id: id.into(),
            repository: "example".into(),
            tag: tag.into(),
            size: 100,
            containers,
            ..Default::default()
        };
        let release = image("one", "stable", 2);
        let mut data = Data::default();
        data.replace_images(vec![
            release.clone(),
            release.clone(),
            image("one", "latest", 2),
            image("two", "test", 0),
        ]);
        assert_eq!(data.images.len(), 3);
        assert_eq!(
            image_usage(&data.images),
            ("100 B / 200 B in use  ·  2 images".into(), 0.5)
        );
        assert_eq!(image_usage(&[]).1, 0.);
        data.selectable = vec!["example:stable".into(), "example:latest".into()];
        data.toggle_select("");
        assert_eq!(data.ids(""), ["example:stable", "example:latest"]);
        data.replace_images(vec![release, image("new", "latest", 0)]);
        assert_eq!(data.ids(""), ["example:stable"]);
        data.replace_images(Vec::new());
        assert!(data.selected.is_empty());
    }

    #[test]
    fn digest_only_references_use_the_repository_and_dangling_images_use_id() {
        let mut image = Image {
            id: "sha256:abc".into(),
            repository: "example".into(),
            tag: "<none>".into(),
            digest: "sha256:def".into(),
            ..Default::default()
        };
        assert_eq!(image_ref(&image), "example@sha256:def");
        image.repository = "<none>".into();
        assert_eq!(image_ref(&image), "sha256:abc");
    }

    fn container(id: &str, project: &str) -> Container {
        Container {
            id: id.into(),
            project: project.into(),
            ..Default::default()
        }
    }

    fn row(id: &str, state: &str, selected: bool) -> Item {
        Item {
            key: id.into(),
            name: id.into(),
            running: state == "running",
            paused: state == "paused",
            selected,
            ..Default::default()
        }
    }

    #[test]
    fn checkboxes_update_the_existing_rows_and_skipped_totals() {
        let mut data = Data::default();
        let mut items = vec![
            row("free", "", false),
            row("used", "", false),
            row("unknown", "", false),
            row("no-date", "", false),
        ];
        items[1].tone = 1;
        items[2].tone = 2;
        items[2].unverified = true;
        items[3].unverified = true;
        data.update_selection(&mut items);
        data.index_rows(&items);
        let rows = model(items);
        assert_eq!(data.select_rows(&rows, Some("used")), (1, 0));
        assert!(rows.row_data(1).unwrap().selected);
        assert_eq!(data.select_rows(&rows, Some("")), (0, 2));
        assert!(rows.iter().all(|row| row.selected));
        assert_eq!(data.select_rows(&rows, Some("unknown")), (0, -1));
        assert_eq!(data.ids(""), ["free", "used", "no-date"]);
        assert_eq!(data.select_rows(&rows, None), (-1, -1));
        assert!(rows.iter().all(|row| !row.selected));
        assert!(data.selected.is_empty());
    }

    #[test]
    fn stale_keys_and_disabled_build_rows_cannot_be_selected() {
        let mut data = Data::default();
        let mut items = vec![row("done", "", false), row("active", "", false)];
        items[1].selection_disabled = true;
        data.update_selection(&mut items);
        data.index_rows(&items);
        let rows = model(items);
        data.select_rows(&rows, Some("active"));
        data.select_rows(&rows, Some("filtered-out"));
        assert!(data.selected.is_empty());
        data.select_rows(&rows, Some(""));
        assert_eq!(data.ids(""), ["done"]);
        assert!(rows.row_data(0).unwrap().selected);
        assert!(!rows.row_data(1).unwrap().selected);
        data.select_rows(&rows, Some(""));
        assert!(data.selected.is_empty());
    }

    #[test]
    fn project_checkboxes_track_children_even_after_collapsing() {
        let mut data = Data {
            containers: vec![container("a", "web"), container("b", "web")],
            ..Default::default()
        };
        let mut children = vec![row("a", "", false), row("b", "", false)];
        data.update_selection(&mut children);
        let items = data.group_containers(children.clone(), -1, false);
        data.index_rows(&items);
        let rows = model(items);
        data.select_rows(&rows, Some("b"));
        assert!(rows.row_data(0).unwrap().partial);
        assert!(!rows.row_data(1).unwrap().selected);
        assert!(rows.row_data(2).unwrap().selected);
        data.select_rows(&rows, Some("project:web"));
        assert!(rows.iter().all(|r| r.selected && !r.partial));

        data.collapsed.insert("project:web".into());
        data.update_selection(&mut children);
        let items = data.group_containers(children, -1, false);
        data.index_rows(&items);
        let rows = model(items);
        data.select_rows(&rows, Some("project:web"));
        assert!(!rows.row_data(0).unwrap().selected);
        assert!(data.selected.is_empty());
        data.select_rows(&rows, Some(""));
        assert!(rows.row_data(0).unwrap().selected);
        assert_eq!(data.ids(""), ["a", "b"]);
    }

    #[test]
    fn standalone_containers_sort_alongside_projects_and_keep_their_own_selection() {
        let mut data = Data {
            containers: vec![
                container("a", "web"),
                container("db", ""),
                container("z", "web"),
            ],
            selected: HashSet::from(["a".into(), "db".into()]),
            ..Default::default()
        };
        let rows = data.group_containers(
            vec![
                row("a", "running", true),
                row("db", "exited", true),
                row("z", "paused", false),
            ],
            0,
            false,
        );
        let keys: Vec<_> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["db", "project:web", "a", "z"]);
        assert!(rows[0].selected && !rows[0].group && !rows[0].child);
        assert!(rows[1].group && !rows[1].child && rows[1].partial && !rows[1].selected);
        assert_eq!(rows[1].hint, "1 of 2 containers running");
        assert!(rows[2].child && rows[3].child);
        assert_eq!(data.groups.len(), 1);
        assert_eq!(data.ids("project:web"), ["a", "z"]);
        assert_eq!(data.ids("db"), ["db"]);
        data.toggle_select("project:web");
        assert!(data.selected.contains("z"));
        data.toggle_select("project:web");
        assert_eq!(data.selected, HashSet::from(["db".into()]));
    }

    #[test]
    fn collapsed_project_actions_only_include_children_matching_the_filter() {
        let mut data = Data {
            containers: vec![container("api", "dev"), container("web", "dev")],
            collapsed: HashSet::from(["project:dev".into()]),
            selected: HashSet::from(["api".into()]),
            ..Default::default()
        };
        let rows = data.group_containers(vec![row("api", "running", true)], -1, false);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].group && !rows[0].expanded && rows[0].selected && !rows[0].partial);
        assert_eq!(rows[0].hint, "1 of 1 container running");
        assert_eq!(data.ids("project:dev"), ["api"]);
        data.toggle_select("project:dev");
        assert!(data.selected.is_empty());
    }

    #[test]
    fn project_tone_distinguishes_uniform_and_mixed_states() {
        let mut data = Data {
            containers: vec![container("a", "app"), container("b", "app")],
            ..Default::default()
        };
        for (a, b, tone) in [
            ("exited", "created", 0),
            ("running", "running", 1),
            ("paused", "paused", 2),
            ("running", "paused", 4),
            ("running", "exited", 4),
            ("paused", "exited", 4),
        ] {
            let rows =
                data.group_containers(vec![row("a", a, false), row("b", b, false)], -1, false);
            assert_eq!(rows[0].tone, tone, "{a}, {b}");
            assert!(!rows[0].selected && !rows[0].partial);
        }
    }

    #[test]
    fn format_resource_columns() {
        assert_eq!(compact_size(300), "300 B");
        assert_eq!(compact_size(8_400_000_000), "8.4 GB");
        assert_eq!(compact_size(10_000_000), "10 MB");
        assert_eq!(calendar_date("unknown"), "—");
        assert_eq!(build_time(78), "1m 18s");
        assert_eq!(build_time(28), "28s");
        assert_eq!(cache_percent(0, 0), None);
        assert_eq!(cache_percent(4, 3), None);
        assert_eq!(cache_percent(3, 4), Some(75.0));
    }

    #[test]
    fn each_visible_port_keeps_its_own_local_tcp_target() {
        let port = |host: &str, public, private, protocol: &str| Port {
            host: host.to_string(),
            public,
            private,
            protocol: protocol.to_string(),
        };
        let ports = [
            port("0.0.0.0", 8080, 80, "tcp"),
            port("::", 8080, 80, "tcp"),
            port("127.0.0.1", 8443, 443, "tcp"),
            port("", 0, 5432, "tcp"),
            port("0.0.0.0", 5353, 53, "udp"),
        ];
        let (port_text, labels) = port_labels(&ports, true);
        assert_eq!(
            port_text,
            "8080:80, 127.0.0.1:8443:443, 5432/tcp, 5353:53/udp"
        );
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0].binding, "0.0.0.0:8080:80/tcp");
        assert_eq!(labels[1].binding, "127.0.0.1:8443:443/tcp");
        assert_eq!(labels[1].offset, 9);
        assert_eq!(labels[1].length, 18);
        assert!(port_labels(&ports, false).1.is_empty());
    }
}
