//! One index's owned routing (docs/specs/shard-modes/SPEC.md, AC-1): the
//! recorded answers through `IndexRouting`, and the live shards a fan-out
//! visits.

use oss_cluster::routing::{DocumentRouting, IndexRouting, UnitLayout};

use crate::routing::{rows, unhex};

#[test]
fn a_moded_index_routes_every_recorded_id_to_the_javas_unit_and_lists_live_units() {
    let rows = rows("units.txt");
    let routings: Vec<IndexRouting> = rows[..3]
        .iter()
        // Shard counts that would route differently by core's function.
        .map(|r| IndexRouting::new(7, 1, 7, Some(r[1].as_bytes())).unwrap())
        .collect();
    for row in &rows[3..] {
        let id = unhex(&row[0]);
        for (at, routing) in routings.iter().enumerate() {
            assert_eq!(
                routing.shard_for(&id, None).unwrap().to_string(),
                row[1 + at],
                "{id:?}"
            );
        }
    }
    for (row, routing) in rows[..3].iter().zip(&routings) {
        let layout = UnitLayout::parse(row[1].as_bytes()).unwrap();
        let mut ids: Vec<u32> = layout.units().iter().map(|u| u.id).collect();
        ids.sort_unstable();
        assert_eq!(routing.live_shards(), ids);
        assert_eq!(routing.live_count(), ids.len());
        assert_eq!(routing.slots(), layout.next_unit_id());
        assert_eq!(routing.layout(), Some(&layout));
    }
    // The adaptive layout has retired ids below its slots: none is listed.
    let adaptive = &routings[1];
    assert!(adaptive.live_count() < usize::try_from(adaptive.slots()).unwrap());
    assert!(adaptive.live_shards().windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn an_index_without_a_mode_routes_as_core_over_every_shard() {
    for row in rows("legacy.txt").iter().take(2_000) {
        let (shards, partition): (u32, u32) = (row[0].parse().unwrap(), row[1].parse().unwrap());
        let routing = IndexRouting::new(shards, partition, shards, None).unwrap();
        let core = DocumentRouting::legacy(shards, partition).unwrap();
        let id = unhex(&row[2]);
        let given = (row[3] != "~").then(|| unhex(&row[3]));
        assert_eq!(
            routing.shard_for(&id, given.as_deref()),
            core.shard_for(&id, given.as_deref())
        );
        assert_eq!(
            routing.shards_for_search(&["a"]),
            core.shards_for_search(&["a"])
        );
        assert_eq!(routing.live_shards(), (0..shards).collect::<Vec<_>>());
        assert_eq!(routing.slots(), shards);
        assert_eq!(routing.layout(), None);
    }
    assert!(IndexRouting::new(0, 1, 0, None).is_err());
    assert!(IndexRouting::new(4, 1, 6, None).is_err());
    assert!(IndexRouting::new(4, 1, 4, Some(b"{}")).is_err());
}

#[test]
fn a_routing_from_a_layout_equals_one_from_its_bytes() {
    let rows = rows("units.txt");
    let layout = UnitLayout::parse(rows[2][1].as_bytes()).unwrap();
    let owned = IndexRouting::units(layout.clone());
    assert_eq!(
        owned,
        IndexRouting::new(1, 1, 1, Some(rows[2][1].as_bytes())).unwrap()
    );
    assert_eq!(owned.document(), DocumentRouting::Units(&layout));
    assert_eq!(
        owned.shards_for_search(&["a", "b"]),
        DocumentRouting::Units(&layout).shards_for_search(&["a", "b"])
    );
}

#[test]
fn live_of_lists_a_layouts_live_units_or_every_shard() {
    let rows = rows("units.txt");
    let adaptive = rows[1][1].as_bytes();
    let layout = UnitLayout::parse(adaptive).unwrap();
    let mut ids: Vec<u32> = layout.units().iter().map(|u| u.id).collect();
    ids.sort_unstable();
    assert_eq!(
        IndexRouting::live_of(layout.next_unit_id(), Some(adaptive)),
        ids
    );
    assert_eq!(IndexRouting::live_of(3, None), vec![0, 1, 2]);
    // A layout that does not read lists nothing rather than guessing.
    assert!(IndexRouting::live_of(3, Some(b"{}")).is_empty());
}
