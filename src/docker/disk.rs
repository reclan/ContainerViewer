use super::{
    DiskCategory, DiskItem, Volume,
    cli::{Fields, JSON, bytes, inspect_many, iso, json, rows, run},
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Mutex,
    time::{Duration, Instant},
};

// A full refresh may run every second. The sidebar only needs a periodic count,
// while the volume table always lists the current inventory.
pub(super) type VolumeCount = Mutex<Option<(Instant, Option<usize>)>>;

pub(super) fn volume_count() -> Option<usize> {
    let session = super::snapshot();
    let mut cache = session
        .volume_count()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((when, count)) = *cache
        && when.elapsed() < Duration::from_secs(15)
    {
        return count;
    }
    let count = run(&["volume", "ls", "--quiet"], 5)
        .ok()
        .map(|list| list.stdout.lines().filter(|s| !s.is_empty()).count());
    *cache = Some((Instant::now(), count));
    count
}

fn mount_owners(containers: Vec<super::Container>) -> HashMap<String, BTreeSet<String>> {
    let mut owners = HashMap::<_, BTreeSet<_>>::new();
    for c in containers {
        let name = if c.name.is_empty() { c.id } else { c.name };
        for mount in c.mounts {
            if mount.r#type == "volume" && !mount.name.is_empty() {
                owners.entry(mount.name).or_default().insert(name.clone());
            }
        }
    }
    owners
}

fn details() -> Result<Value> {
    json(&["system", "df", "--verbose", "--format", JSON], 120)
}

pub fn volumes() -> Result<Vec<Volume>> {
    super::snapshot().run(read_volumes)
}

fn read_volumes() -> Result<Vec<Volume>> {
    let inventory = run(&["volume", "ls", "--quiet"], 30)?;
    let names: Vec<_> = inventory.stdout.lines().filter(|s| !s.is_empty()).collect();
    *super::snapshot()
        .volume_count()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), Some(names.len())));
    if names.is_empty() {
        return Ok(Vec::new());
    }
    // system df can omit non-local drivers or fail independently of volume ls.
    let data = details().unwrap_or(Value::Null);
    let usage: HashMap<_, _> = data
        .list("Volumes")
        .iter()
        .map(|v| (v.s("Name"), v))
        .collect();
    let volumes = inspect_many("volume", &names)?;
    // df can truncate mount names. Use exact volume names from one batch of
    // container inspections, including stopped containers and repeat mounts.
    let owners = if volumes.iter().any(|v| !usage.contains_key(v.s("Name"))) {
        mount_owners(super::containers()?)
    } else if usage.values().any(|v| v.count("Links") > 0) {
        // If only the names are inaccessible we can still show df's link count.
        mount_owners(super::containers().unwrap_or_default())
    } else {
        HashMap::new()
    };
    Ok(volumes
        .iter()
        .map(|row| {
            let summary = usage.get(row.s("Name"));
            let mounts = owners.get(row.s("Name"));
            Volume {
                name: row.text("Name"),
                driver: row.text("Driver"),
                mountpoint: row.text("Mountpoint"),
                created: iso(row.s("CreatedAt")),
                size: summary
                    .map(|v| v.s("Size"))
                    .filter(|s| s.starts_with(|ch: char| ch.is_ascii_digit()))
                    .map(bytes),
                links: summary
                    .map_or(0, |v| v.count("Links"))
                    .max(mounts.map_or(0, BTreeSet::len)),
                mounted_by: mounts
                    .map(|names| {
                        names
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default(),
                scope: row.text("Scope"),
                project: row["Labels"].text("com.docker.compose.project"),
            }
        })
        .collect())
}

fn image_items(records: &[Value]) -> Vec<DiskItem> {
    // Tags may share an image ID. List its size only once in the storage view.
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut items: Vec<DiskItem> = Vec::new();
    for row in records {
        let name = match (row.s("Repository"), row.s("Tag")) {
            ("<none>", _) => row.text("ID"),
            (repository, "<none>") => repository.to_owned(),
            (repository, tag) => format!("{repository}:{tag}"),
        };
        if let Some(&i) = index.get(row.s("ID")) {
            items[i].name.push_str(", ");
            items[i].name.push_str(&name);
            continue;
        }
        index.insert(row.s("ID"), items.len());
        items.push(DiskItem {
            id: row.text("ID"),
            name,
            size: bytes(row.s("Size")),
            active: row.count("Containers") > 0,
            created: iso(row.s("CreatedAt")),
            shared_size: bytes(row.s("SharedSize")),
            unique_size: bytes(row.s("UniqueSize")),
            ..Default::default()
        });
    }
    items
}

pub(super) fn categories(summary: &[Value], data: &Value) -> Vec<DiskCategory> {
    let mut result = Vec::new();
    for row in summary {
        let (kind, items) = match row.s("Type") {
            "Images" => ("images", image_items(data.list("Images"))),
            "Containers" => (
                "containers",
                data.list("Containers")
                    .iter()
                    .map(|item| DiskItem {
                        id: item.text("ID"),
                        name: item.text("Names"),
                        size: bytes(item.s("Size")),
                        active: matches!(item.s("State"), "running" | "restarting" | "paused"),
                        created: iso(item.s("CreatedAt")),
                        ..Default::default()
                    })
                    .collect(),
            ),
            "Local Volumes" => (
                "volumes",
                data.list("Volumes")
                    .iter()
                    .map(|item| DiskItem {
                        id: item.text("Name"),
                        name: item.text("Name"),
                        size: bytes(item.s("Size")),
                        active: item.count("Links") > 0,
                        ..Default::default()
                    })
                    .collect(),
            ),
            "Build Cache" => (
                "cache",
                data.list("BuildCache")
                    .iter()
                    .map(|item| DiskItem {
                        id: item.text("ID"),
                        name: if item.s("Description").is_empty() {
                            item.text("CacheType")
                        } else {
                            item.text("Description")
                        },
                        size: bytes(item.s("Size")),
                        active: item["InUse"].as_bool().unwrap_or(item.s("InUse") == "true"),
                        created: iso(item.s("CreatedAt")),
                        last_used: iso(item.s("LastUsedAt")),
                        ..Default::default()
                    })
                    .collect(),
            ),
            _ => continue,
        };
        // Trust the daemon's reclaimable totals. Shared layers invalidate per-row summation.
        result.push(DiskCategory {
            kind: kind.to_owned(),
            total: row.count("TotalCount"),
            active: row.count("Active"),
            size: bytes(row.s("Size")),
            reclaimable: bytes(row.s("Reclaimable")),
            items,
        });
    }
    result
}

pub fn disk_size() -> Result<u64> {
    let summary = rows(&["system", "df", "--format", JSON], 120)?;
    Ok(summary.iter().map(|row| bytes(row.s("Size"))).sum())
}

pub fn disk() -> Result<Vec<DiskCategory>> {
    super::snapshot().run(|| {
        let summary = rows(&["system", "df", "--format", JSON], 120)?;
        Ok(categories(&summary, &details()?))
    })
}

#[cfg(test)]
mod tests {
    use super::mount_owners;
    use crate::docker::{Container, Mount};

    #[test]
    fn owners_include_stopped_containers_and_deduplicate_repeated_mounts() {
        let mount = |kind: &str| Mount {
            name: "data".into(),
            r#type: kind.into(),
            ..Default::default()
        };
        let owners = mount_owners(vec![
            Container {
                name: "web".into(),
                state: "running".into(),
                mounts: vec![mount("volume"), mount("volume")],
                ..Default::default()
            },
            Container {
                name: "db".into(),
                state: "exited".into(),
                mounts: vec![mount("volume")],
                ..Default::default()
            },
            Container {
                name: "other".into(),
                mounts: vec![mount("bind")],
                ..Default::default()
            },
        ]);
        assert!(owners["data"].iter().eq(["db", "web"]));
    }
}
