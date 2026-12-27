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
const COUNT_TTL: Duration = Duration::from_secs(15);

pub(super) fn volume_count() -> Option<usize> {
    let session = super::snapshot();
    let cached = *session
        .volume_count()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((when, count)) = cached
        && when.elapsed() < COUNT_TTL
    {
        return count;
    }
    let started = Instant::now();
    let count = run(&["volume", "ls", "--quiet"], 5)
        .ok()
        .map(|list| list.stdout.lines().filter(|s| !s.is_empty()).count());
    publish_count(started, count)
}

// Queries run without the cache lock. Keep the newest successful count
// when two requests overlap, even if the sidebar query times out.
fn publish_count(started: Instant, count: Option<usize>) -> Option<usize> {
    let session = super::snapshot();
    let mut cache = session
        .volume_count()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((when, Some(previous))) = *cache
        && (when > started || (count.is_none() && when.elapsed() < COUNT_TTL))
    {
        return Some(previous);
    }
    *cache = Some((started, count));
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
    super::snapshot().run(|| read_inventory(true, |_| {}))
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

#[derive(Default)]
struct Usage {
    size: Option<u64>,
    links: Option<usize>,
}

#[derive(Default)]
pub struct VolumeUsage(HashMap<String, Usage>);

impl VolumeUsage {
    // Docker may omit volumes managed by plugins. Never downgrade an exact
    // mount count (including stopped containers) based on a disk report.
    pub fn apply(&self, volumes: &mut [Volume]) {
        for volume in volumes {
            let usage = self.0.get(&volume.name);
            volume.size = usage.and_then(|v| v.size);
            volume.links = volume.links.max(usage.and_then(|v| v.links));
        }
    }
}

pub fn volume_usage() -> Result<VolumeUsage> {
    let data = details()?;
    Ok(VolumeUsage(
        data.list("Volumes")
            .iter()
            .map(|row| {
                let size = row.s("Size");
                let usage = Usage {
                    size: size
                        .starts_with(|ch: char| ch.is_ascii_digit())
                        .then(|| bytes(size)),
                    links: row["Links"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .or_else(|| row.s("Links").trim().parse().ok()),
                };
                (row.text("Name"), usage)
            })
            .collect(),
    ))
}

/// Fetch the table and exact mount owners without waiting for system df.
/// The removal path still checks a fresh inventory including the disk report.
pub fn volume_inventory() -> Result<Vec<Volume>> {
    volume_inventory_with_preview(|_| {})
}

/// Publish inspected metadata if container inspections are still pending. Usage
/// remains unknown in the preview, so no volume is eligible for bulk deletion.
pub fn volume_inventory_with_preview(preview: impl FnOnce(&[Volume])) -> Result<Vec<Volume>> {
    super::snapshot().run(|| read_inventory(false, preview))
}

fn read_inventory(with_usage: bool, preview: impl FnOnce(&[Volume])) -> Result<Vec<Volume>> {
    let started = Instant::now();
    let inventory = super::cli::read(&["volume", "ls", "--quiet"], 30)?;
    let names: Vec<_> = inventory.stdout.lines().filter(|s| !s.is_empty()).collect();
    publish_count(started, Some(names.len()));
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let usage = if with_usage {
        volume_usage().unwrap_or_default()
    } else {
        VolumeUsage::default()
    };
    let inspect_volumes = || -> Result<Vec<Volume>> {
        Ok(inspect_many("volume", &names)?
            .iter()
            .map(volume_metadata)
            .collect())
    };
    let owners = || super::containers().ok().map(mount_owners);
    let (mut volumes, owners) = if with_usage {
        let volumes = inspect_volumes()?;
        let unused = volumes
            .iter()
            .all(|v| usage.0.get(&v.name).is_some_and(|v| v.links == Some(0)));
        (
            volumes,
            if unused {
                Some(HashMap::new())
            } else {
                owners()
            },
        )
    } else {
        let session = super::snapshot();
        std::thread::scope(|scope| -> Result<_> {
            let task = scope.spawn(move || session.run(owners));
            let volumes = inspect_volumes()?;
            if !task.is_finished() {
                preview(&volumes);
            }
            Ok((volumes, task.join().unwrap_or_default()))
        })?
    };
    if let Some(owners) = owners {
        for volume in &mut volumes {
            let mounts = owners.get(&volume.name);
            volume.links = Some(mounts.map_or(0, BTreeSet::len));
            if let Some(mounts) = mounts {
                volume.mounted_by = mounts
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
            }
        }
    }
    usage.apply(&mut volumes);
    Ok(volumes)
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
    // These are daemon paths. A Linux path has no drive prefix on Windows.
    let volume = mount.as_str()?.strip_suffix("/_data")?;
    let (parent, directory) = volume.rsplit_once('/')?;
    (directory == name && parent.starts_with('/') && parent.len() > 1).then(|| parent.to_owned())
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
    fn a_missing_disk_report_expires_sizes_and_preserves_inspected_usage() {
        let mut volumes = [Some(0), Some(2), None].map(|links| super::Volume {
            size: Some(42),
            links,
            ..Default::default()
        });
        super::VolumeUsage::default().apply(&mut volumes);
        assert!(volumes.iter().all(|volume| volume.size.is_none()));
        assert_eq!(volumes.map(|volume| volume.links), [Some(0), Some(2), None]);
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
