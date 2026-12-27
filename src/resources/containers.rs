//! Compose grouping and live CPU / memory updates.
use super::{Data, bytes, compact_memory, order};
use crate::{AppWindow, Item, View, docker::Stats};
use slint::{ComponentHandle, Model, ModelRc, SharedString};
use std::collections::HashMap;

pub(super) fn metrics(stats: Option<&Stats>) -> (SharedString, SharedString) {
    match stats {
        Some(s) => (
            format!("{:.1}%", s.cpu).into(),
            compact_memory(s.memory).into(),
        ),
        None => ("—".into(), "—".into()),
    }
}

impl Data {
    // The statistics columns are the only ones whose ordering can change
    // between samples. Preserve the current Slint model in all other cases.
    pub fn refresh_stats(&mut self, ui: &AppWindow) {
        let view = ui.global::<View>();
        if matches!(view.get_sort_column(), 4 | 5) {
            self.render(ui);
        } else {
            self.patch_stats(&view.get_rows());
        }
    }

    fn patch_stats(&self, rows: &ModelRc<Item>) {
        for (index, mut row) in rows.iter().enumerate() {
            let (cpu, memory) = if let Some(children) = self.groups.get(row.key.as_str()) {
                self.group_metrics(children)
            } else {
                metrics(self.stats.get(row.key.as_str()))
            };
            if row.value != cpu || row.last != memory {
                row.value = cpu;
                row.last = memory;
                rows.set_row_data(index, row);
            }
        }
    }

    fn group_metrics(&self, children: &[String]) -> (SharedString, SharedString) {
        let (cpu, memory) = children
            .iter()
            .filter_map(|id| self.stats.get(id))
            .fold((0., 0u64), |(cpu, mem), s| {
                (cpu + s.cpu, mem.saturating_add(s.memory))
            });
        (format!("{cpu:.1}%").into(), bytes(memory).into())
    }

    // The input contains only filtered, sorted containers. Keep their order within
    // projects and include collapsed children in project actions and selection.
    pub(super) fn group_containers(&mut self, rows: Vec<Item>, sort: i32, desc: bool) -> Vec<Item> {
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
            order::by_name(&mut roots, desc, |row| &row.name);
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
            let (value, last) = self.group_metrics(&self.groups[&key]);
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
                value,
                last,
                ..root
            });
            if expanded {
                grouped.append(&mut children);
            }
        }
        grouped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PortLabel, resources::model};

    #[test]
    fn patch_metrics_keeps_collapsed_selections_and_visible_port_links() {
        let mut data = Data::default();
        data.groups
            .insert("project:pair".into(), vec!["a".into(), "b".into()]);
        for (id, cpu) in [("a", 1.5), ("b", 2.25), ("c", 8.)] {
            data.stats.insert(
                id.into(),
                Stats {
                    cpu,
                    memory: 1 << 20,
                    ..Default::default()
                },
            );
        }
        let group = Item {
            key: "project:pair".into(),
            group: true,
            partial: true,
            tone: 4,
            ..Default::default()
        };
        let leaf = Item {
            key: "c".into(),
            selected: true,
            running: true,
            extra: "8080".into(),
            ports: model(vec![PortLabel {
                binding: "8080:80".into(),
                ..Default::default()
            }]),
            ..Default::default()
        };
        let rows = model(vec![group.clone(), leaf.clone()]);
        data.patch_stats(&rows);
        assert_eq!(
            rows.row_data(0).unwrap(),
            Item {
                value: "3.8%".into(),
                last: "2.10 MB".into(),
                ..group
            }
        );
        assert_eq!(
            rows.row_data(1).unwrap(),
            Item {
                value: "8.0%".into(),
                last: "1M".into(),
                ..leaf.clone()
            }
        );
        data.stats.clear();
        data.patch_stats(&rows);
        assert_eq!(
            rows.row_data(1).unwrap(),
            Item {
                value: "—".into(),
                last: "—".into(),
                ..leaf
            }
        );
    }
}
