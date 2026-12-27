//! Numeric keys stay paired with their rows, including duplicate build references.
use crate::Item;
use slint::SharedString;
use std::cmp::Reverse;

pub(super) fn by_name<T>(rows: &mut [T], desc: bool, name: impl Fn(&T) -> &SharedString) {
    if desc {
        rows.sort_by_cached_key(|row| Reverse(name(row).to_lowercase()));
    } else {
        rows.sort_by_cached_key(|row| name(row).to_lowercase());
    }
}

pub(super) fn sorted(mut entries: Vec<(Item, f64)>, page: i32, sort: i32, desc: bool) -> Vec<Item> {
    if sort == 0 {
        by_name(&mut entries, desc, |(item, _)| &item.name);
    } else if sort > 0 {
        entries.sort_by(|(a, x), (b, y)| {
            let order = match sort {
                1 => a.status.cmp(&b.status),
                2 => a.info.cmp(&b.info),
                6 => a.subtitle.cmp(&b.subtitle),
                5 if page == 4 => a.platform.cmp(&b.platform),
                4 if page == 3 => a.value.cmp(&b.value),
                _ => x.total_cmp(y),
            };
            if desc { order.reverse() } else { order }
        });
    }
    entries.into_iter().map(|(item, _)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, number: f64) -> (Item, f64) {
        (
            Item {
                key: "same-ref".into(),
                name: name.into(),
                ..Default::default()
            },
            number,
        )
    }

    #[test]
    fn folded_names_keep_their_input_order_on_ties_in_both_directions() {
        let entries = vec![entry("Ёж", 0.), entry("ёж", 0.), entry("Agent", 0.)];
        for (desc, expected) in [
            (true, ["Ёж", "ёж", "Agent"]),
            (false, ["Agent", "Ёж", "ёж"]),
        ] {
            let rows = sorted(entries.clone(), 0, 0, desc);
            assert!(rows.iter().map(|r| r.name.as_str()).eq(expected));
        }
    }

    #[test]
    fn numeric_keys_belong_to_rows_even_for_shared_build_references() {
        let entries = vec![entry("slow", 15.), entry("fast", 2.), entry("middle", 9.)];
        let rows = sorted(entries, 4, 3, false);
        assert!(
            rows.iter()
                .map(|r| r.name.as_str())
                .eq(["fast", "middle", "slow"])
        );
    }

    #[test]
    fn creation_order_compares_instants_in_different_time_zones() {
        let created = |t| crate::resources::numeric(5, 0, 0, t);
        let entries = vec![
            entry("later", created("2026-01-01T00:00:00Z")),
            entry("earlier", created("2026-01-01T02:00:00+03:00")),
        ];
        assert_eq!(sorted(entries, 1, 5, false)[0].name, "earlier");
    }
}
