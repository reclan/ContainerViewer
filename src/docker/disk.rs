use super::{
    DiskCategory, DiskItem, Volume,
    cli::{Fields, JSON, bytes, inspect_many, iso, json, rows, run},
};
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;

fn details() -> Result<Value> {
    json(&["system", "df", "--verbose", "--format", JSON], 120)
}

pub fn volumes() -> Result<Vec<Volume>> {
    let inventory = run(&["volume", "ls", "--quiet"], 30)?;
    let names: Vec<_> = inventory.stdout.lines().filter(|s| !s.is_empty()).collect();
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
    let mut fallback = HashMap::<String, usize>::new();
    if volumes.iter().any(|v| !usage.contains_key(v.s("Name"))) {
        for c in super::containers()? {
            let mounted: std::collections::HashSet<_> = c
                .mounts
                .into_iter()
                .filter(|m| m.r#type == "volume")
                .map(|m| m.name)
                .collect();
            for name in mounted {
                *fallback.entry(name).or_default() += 1;
            }
        }
    }
    Ok(volumes
        .iter()
        .map(|row| {
            let summary = usage.get(row.s("Name"));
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
                    .map(|v| v.count("Links"))
                    .unwrap_or_else(|| fallback.get(row.s("Name")).copied().unwrap_or(0)),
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

pub fn disk() -> Result<Vec<DiskCategory>> {
    let summary = rows(&["system", "df", "--format", JSON], 120)?;
    Ok(categories(&summary, &details()?))
}
