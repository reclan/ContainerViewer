use super::{
    DiskCategory, DiskItem, Volume,
    cli::{Fields, JSON, bytes, inspect_many, iso, json, rows, run},
};
use anyhow::Result;
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    path::Path,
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

pub(super) fn volume_metadata(row: &Value) -> Volume {
    Volume {
        name: row.text("Name"),
        driver: row.text("Driver"),
        mountpoint: row.text("Mountpoint"),
        created: iso(row.s("CreatedAt")),
        scope: row.text("Scope"),
        project: row["Labels"].text("com.docker.compose.project"),
        ..Default::default()
    }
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
    let reported_links = |volume: &Value| {
        let row = usage.get(volume.s("Name"))?;
        row["Links"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .or_else(|| row.s("Links").trim().parse().ok())
    };
    // df can truncate mount names. Use exact volume names from one batch of
    // container inspections, including stopped containers and repeat mounts.
    // An absent or invalid Links value requires a successful lookup, too.
    let owners = if volumes.iter().all(|v| reported_links(v) == Some(0)) {
        Some(HashMap::new())
    } else {
        // If inspection is unavailable, keep known df counts and leave
        // unreported usage unknown instead of treating it as zero.
        super::containers().ok().map(mount_owners)
    };
    Ok(volumes
        .iter()
        .map(|row| {
            let summary = usage.get(row.s("Name"));
            let mounts = owners.as_ref().and_then(|map| map.get(row.s("Name")));
            let inspected = owners.as_ref().map(|_| mounts.map_or(0, BTreeSet::len));
            Volume {
                size: summary
                    .map(|v| v.s("Size"))
                    .filter(|s| s.starts_with(|ch: char| ch.is_ascii_digit()))
                    .map(bytes),
                links: reported_links(row).max(inspected),
                mounted_by: mounts
                    .map(|names| {
                        names
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default(),
                ..volume_metadata(row)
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
            items[i].active |= row.count("Containers") > 0;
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

fn protected_container(row: &Value) -> bool {
    match row.s("State") {
        "created" | "exited" | "dead" => false,
        // Older clients may omit the machine-readable state. Only classify
        // explicitly stopped statuses as removable when that happens.
        "" => !matches!(
            row.s("Status").split_whitespace().next(),
            Some("Created" | "Exited" | "Dead")
        ),
        _ => true,
    }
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
                        active: protected_container(item),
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

pub fn disk_reclaimable() -> Result<u64> {
    let summary = rows(&["system", "df", "--format", JSON], 120)?;
    // Use the same categories as the panel. The dangling-only option is a
    // subset of the images figure and must not be added to it.
    Ok(categories(&summary, &Value::Null)
        .iter()
        .map(|category| category.reclaimable)
        .sum())
}

// Mountpoints belong to the selected engine, which can be remote. Never
// probe this machine's filesystem or assume a path below DockerRootDir.
fn volume_parent(mount: &Value, name: &str) -> Option<String> {
    let mount = Path::new(mount.as_str()?);
    let volume = mount.parent()?;
    let parent = volume.parent()?;
    (mount.is_absolute()
        && mount.file_name()? == "_data"
        && volume.file_name()? == name
        && parent.parent().is_some())
    .then(|| parent.to_string_lossy().into_owned())
}

impl DiskCategory {
    /// Best-effort location hint. Bound the optional lookup to one small
    /// batch of mountpoints. A missing or mixed directory has no single path.
    pub fn volume_directory(&self) -> Option<String> {
        if self.kind != "volumes"
            || self.total != self.items.len()
            || !(1..=64).contains(&self.total)
        {
            return None;
        }
        let mut args = vec!["volume", "inspect", "--"];
        args.extend(self.items.iter().map(|item| item.id.as_str()));
        let inspected = json(&args, 5).ok()?;
        let mounts = inspected.as_array()?;
        if mounts.len() != self.items.len() {
            return None;
        }
        let root = volume_parent(&mounts[0]["Mountpoint"], &self.items[0].id)?;
        for (mount, item) in mounts.iter().zip(&self.items) {
            if mount.s("Name") != item.id || volume_parent(&mount["Mountpoint"], &item.id)? != root
            {
                return None;
            }
        }
        Some(root)
    }
}

pub fn disk() -> Result<Vec<DiskCategory>> {
    super::snapshot().run(|| {
        let summary = rows(&["system", "df", "--format", JSON], 120)?;
        Ok(categories(&summary, &details()?))
    })
}

#[cfg(test)]
mod tests {
    use super::{categories, mount_owners, protected_container, volume_parent};
    use crate::docker::{Container, Mount};
    use serde_json::{Value, json};

    #[test]
    fn reclaimable_totals_include_only_supported_cleanup_categories() {
        let groups = categories(
            &[
                json!({"Type":"Images","Size":"10GB","Reclaimable":"2.2GB (22%)"}),
                json!({"Type":"Local Volumes","Size":"500MB","Reclaimable":"125MB (25%)"}),
                json!({"Type":"Other","Size":"10GB","Reclaimable":"7GB (70%)"}),
            ],
            &Value::Null,
        );
        assert_eq!(
            groups.iter().map(|g| g.reclaimable).sum::<u64>(),
            2_325_000_000
        );
    }

    #[test]
    fn volume_directories_require_reported_matching_mountpoints() {
        assert_eq!(
            volume_parent(&json!("/mnt/engine/vols/cache/_data"), "cache").as_deref(),
            Some("/mnt/engine/vols")
        );
        assert_eq!(
            volume_parent(&json!("/mnt/driver/other/_data"), "cache"),
            None
        );
        assert_eq!(volume_parent(&json!("/mnt/bind/cache"), "cache"), None);
        assert_eq!(volume_parent(&json!("volumes/cache/_data"), "cache"), None);
    }

    #[test]
    fn active_and_unknown_container_states_are_protected() {
        for state in ["running", "paused", "restarting", "removing", "unknown"] {
            assert!(protected_container(&json!({"State":state})));
        }
        assert!(protected_container(
            &json!({"Status":"Up 3 hours (Paused)"})
        ));
        assert!(!protected_container(
            &json!({"Status":"Exited (0) 2 hours ago"})
        ));
        assert!(!protected_container(&json!({"State":"created"})));
    }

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
