use crate::{AppWindow, Item, Metric, View, docker::*};
use chrono::{DateTime, Utc};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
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
    pub stats: HashMap<String, Stats>,
    pub selected: HashSet<String>,
    pub collapsed: HashSet<String>,
    pub visible: Vec<String>,
    pub groups: HashMap<String, Vec<String>>,
    pub history: VecDeque<[f64; 3]>,
    pub request: u64,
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

fn elapsed(s: i64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d", s / 86400),
    }
}

fn age(t: &str) -> String {
    DateTime::parse_from_rfc3339(t)
        .map(|t| {
            format!(
                "{} ago",
                elapsed((Utc::now() - t.to_utc()).num_seconds().max(0))
            )
        })
        .unwrap_or_else(|_| "—".into())
}

fn duration(b: &Build) -> i64 {
    let Ok(start) = DateTime::parse_from_rfc3339(&b.created) else {
        return 0;
    };
    let end = DateTime::parse_from_rfc3339(&b.completed)
        .map(|v| v.to_utc())
        .unwrap_or_else(|_| Utc::now());
    (end - start.to_utc()).num_seconds().max(0)
}

pub fn short(s: &str) -> String {
    s.strip_prefix("sha256:")
        .unwrap_or(s)
        .chars()
        .take(12)
        .collect()
}
pub fn image_ref(i: &Image) -> String {
    if i.repository == "<none>" || i.tag == "<none>" {
        i.id.clone()
    } else {
        format!("{}:{}", i.repository, i.tag)
    }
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

fn sparkline(vals: &[f64], color: &str) -> slint::Image {
    if vals.is_empty() {
        return Default::default();
    }
    let max = vals.iter().copied().fold(0.01, f64::max);
    let min = vals
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min)
        .min(max * 0.94);
    let mut points = String::new();
    for (i, v) in vals.iter().enumerate() {
        let x = if vals.len() == 1 {
            94.
        } else {
            1. + 93. * i as f64 / (vals.len() - 1) as f64
        };
        let y = 25. - (v - min) * 21. / (max - min);
        points.push_str(&format!("{x},{y:.2} "));
    }
    let x = if vals.len() == 1 { 94 } else { 1 };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="28" viewBox="0 0 96 28">
      <polygon points="{x},27 {points}94,27" fill="{color}" fill-opacity="0.12"/>
      <polyline points="{points}" fill="none" stroke="{color}" stroke-width="1.8" stroke-linejoin="round"/>
      <circle cx="94" cy="{:.2}" r="1.9" fill="{color}"/></svg>"#,
        25. - (vals.last().unwrap() - min) * 21. / (max - min)
    );
    slint::Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

pub fn page_config(view: &View<'_>) {
    let (cols, filters): (&[&str], &[&str]) = match view.get_page() {
        0 => (
            &["Name", "Status", "Image", "Ports", "CPU", "Memory"],
            &["All", "Running", "Paused", "Stopped"],
        ),
        1 => (
            &[
                "Repository",
                "Status",
                "Tag",
                "Size",
                "In use by",
                "Created",
            ],
            &["All", "In use", "Unused", "Dangling"],
        ),
        3 => (
            &["Name", "Status", "Driver", "Size", "Links", "Created"],
            &["All", "In use", "Unused"],
        ),
        4 => (
            &[
                "Build", "Status", "Builder", "Duration", "Cached", "Started",
            ],
            &["All", "Completed", "Failed", "Running"],
        ),
        _ => (&[], &[]),
    };
    view.set_headings(strings(cols));
    view.set_filters(strings(filters));
}

impl Data {
    pub fn metrics(&mut self, ui: &AppWindow) {
        let view = ui.global::<View>();
        let cpu = self.stats.values().map(|s| s.cpu).sum::<f64>();
        let ram = self.stats.values().map(|s| s.memory).sum::<u64>();
        let rx = self.stats.values().map(|s| s.net_in).sum::<u64>();
        let tx = self.stats.values().map(|s| s.net_out).sum::<u64>();
        if self.history.len() == 32 {
            self.history.pop_front();
        }
        self.history.push_back([cpu, ram as f64, (rx + tx) as f64]);
        let metrics = [
            (
                "CPU",
                format!("{cpu:.2}%"),
                format!("{} cores", self.engine.cpus),
                "#5486f5",
            ),
            (
                "Memory",
                bytes(ram),
                format!("of {}", bytes(self.engine.memory)),
                "#9463eb",
            ),
            (
                "Network",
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
            self.visible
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

    pub fn toggle_select(&mut self, key: &str) {
        let ids = if key.is_empty() {
            self.visible.clone()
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
                format!(
                    "{running} running   ·   {} containers",
                    self.containers.len()
                )
                .into(),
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
                    .map(|p| format!("{}:{}:{}/{}", p.host, p.public, p.private, p.protocol))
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
                let group = view.get_grouped() && !c.project.is_empty();
                if group {
                    self.groups
                        .entry(format!("project:{}", c.project))
                        .or_default()
                        .push(c.id.clone());
                }
                let stats = self.stats.get(&c.id);
                let port = c.ports.iter().find(|p| p.protocol == "tcp");
                let port_label = port
                    .or_else(|| c.ports.first())
                    .map(|p| format!("{}:{}", p.public, p.private))
                    .unwrap_or_else(|| "—".into());
                let cpu = stats.map_or(0., |s| s.cpu);
                let ram = stats.map_or(0, |s| s.memory);
                add(
                    Item {
                        key: c.id.as_str().into(),
                        name: c.name.as_str().into(),
                        subtitle: short(&c.id).into(),
                        status: if c.health == "unhealthy" {
                            "Unhealthy".into()
                        } else {
                            title(&c.state).into()
                        },
                        tone: if c.health == "unhealthy" {
                            3
                        } else if running {
                            1
                        } else if paused {
                            2
                        } else {
                            0
                        },
                        info: c.image.as_str().into(),
                        extra: port_label.into(),
                        link: port.is_some() && running,
                        hint: ports.into(),
                        value: stats
                            .map(|_| format!("{cpu:.2}%"))
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        last: stats
                            .map(|_| bytes(ram))
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        running,
                        paused,
                        child: group,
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
                        info: i.tag.as_str().into(),
                        extra: bytes(i.size).into(),
                        value: i.containers.to_string().into(),
                        last: age(&i.created).into(),
                        ..Default::default()
                    },
                    numeric(sort, i.size, i.containers, &i.created),
                );
            }
        } else if page == 3 {
            for v in &self.volumes {
                let used = v.links > 0;
                if (filter == 1 && !used)
                    || (filter == 2 && used)
                    || !matches(&query, &[&v.name, &v.project, &v.driver])
                {
                    continue;
                }
                add(
                    Item {
                        key: v.name.as_str().into(),
                        name: v.name.as_str().into(),
                        subtitle: v.project.as_str().into(),
                        status: if used { "In use" } else { "Unused" }.into(),
                        tone: if used { 1 } else { 0 },
                        info: v.driver.as_str().into(),
                        extra: v.size.map(bytes).unwrap_or_else(|| "—".into()).into(),
                        value: v.links.to_string().into(),
                        last: age(&v.created).into(),
                        ..Default::default()
                    },
                    numeric(sort, v.size.unwrap_or_default(), v.links, &v.created),
                );
            }
        } else if page == 4 {
            for b in &self.builds {
                let tone = match b.status.to_lowercase().as_str() {
                    "completed" => 1,
                    "running" => 2,
                    _ => 3,
                };
                if !(match filter {
                    1 => tone == 1,
                    2 => tone == 3,
                    3 => tone == 2,
                    _ => true,
                }) || !matches(&query, &[&b.name, &b.ref_id, &b.status])
                {
                    continue;
                }
                add(
                    Item {
                        key: b.ref_id.as_str().into(),
                        name: b.name.as_str().into(),
                        subtitle: b.ref_id.rsplit('/').next().unwrap_or("").into(),
                        status: b.status.as_str().into(),
                        tone,
                        info: b.ref_id.split('/').next().unwrap_or("").into(),
                        extra: elapsed(duration(b)).into(),
                        value: format!("{}/{}", b.cached_steps, b.total_steps).into(),
                        last: age(&b.created).into(),
                        ..Default::default()
                    },
                    numeric(sort, duration(b) as u64, b.cached_steps, &b.created),
                );
            }
        }
        if sort >= 0 {
            let desc = view.get_desc();
            rows.sort_by(|a, b| {
                let ordering = match sort {
                    0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    1 => a.status.cmp(&b.status),
                    2 => a.info.cmp(&b.info),
                    _ => order[a.key.as_str()].total_cmp(&order[b.key.as_str()]),
                };
                if desc { ordering.reverse() } else { ordering }
            });
        }
        self.visible = rows.iter().map(|r| r.key.to_string()).collect();
        let visible: HashSet<_> = self.visible.iter().collect();
        self.selected.retain(|id| visible.contains(id));
        view.set_selected(self.selected.len() as i32);
        view.set_all_selected(
            !self.selected.is_empty() && self.visible.len() == self.selected.len(),
        );
        for r in &mut rows {
            r.selected = self.selected.contains(r.key.as_str());
        }
        if !self.groups.is_empty() {
            let mut grouped = Vec::new();
            let mut seen = HashSet::new();
            let lookup: HashMap<_, _> = self
                .groups
                .iter()
                .flat_map(|(g, ids)| ids.iter().map(move |id| (id.as_str(), g)))
                .collect();
            for r in &rows {
                let Some(group) = lookup.get(r.key.as_str()) else {
                    grouped.push(r.clone());
                    continue;
                };
                if !seen.insert(group.as_str()) {
                    continue;
                }
                let mut children = rows
                    .iter()
                    .filter(|r| lookup.get(r.key.as_str()) == Some(group))
                    .cloned()
                    .collect::<Vec<_>>();
                let expanded = !self.collapsed.contains(*group);
                let running = children.iter().any(|r| r.running);
                let paused = children.iter().any(|r| r.paused);
                let count = children.iter().filter(|r| r.running).count();
                let cpu = children
                    .iter()
                    .filter_map(|r| self.stats.get(r.key.as_str()))
                    .map(|s| s.cpu)
                    .sum::<f64>();
                let mem = children
                    .iter()
                    .filter_map(|r| self.stats.get(r.key.as_str()))
                    .map(|s| s.memory)
                    .sum::<u64>();
                grouped.push(Item {
                    key: group.as_str().into(),
                    name: group.trim_start_matches("project:").into(),
                    group: true,
                    selected: children.iter().all(|r| r.selected),
                    running,
                    paused,
                    expanded,
                    status: format!("{count}/{} up", children.len()).into(),
                    tone: if running { 1 } else { 0 },
                    info: "Compose".into(),
                    value: format!("{cpu:.2}%").into(),
                    last: bytes(mem).into(),
                    ..Default::default()
                });
                if expanded {
                    grouped.append(&mut children);
                }
            }
            rows = grouped;
        }
        if slint::Model::iter(&view.get_rows()).ne(rows.iter().cloned()) {
            view.set_rows(model(rows));
        }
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
