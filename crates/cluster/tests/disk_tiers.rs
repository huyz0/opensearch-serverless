//! docs/specs/ebs-disk-weights AC-5 to AC-7: the holder ranking places
//! nodes by disk class first; `ok` and `low` rank alike, `high` last,
//! `flood` never a new pick, while readers still reach the holders the gate
//! asked before a class changed.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_cluster::copies::{
    CopyRule, PEER_TAIL, WriterCopy, holders_to_ask_with, peer_candidates, ranked,
};
use oss_cluster::placement::{
    ROLE_SEARCH, RampConfig, ShardKey, readers_for_at, readers_tiered_at,
};
use oss_format::{DiskClass, NodeLease};
use proptest::prelude::*;

const NOW: i64 = 1_000_000;

fn fleet(zones: &[u8]) -> Vec<NodeLease> {
    zones
        .iter()
        .enumerate()
        .map(|(i, z)| {
            let mut lease = NodeLease::new(&format!("n{i}"), &format!("e{i}"), "h:1", NOW + 60_000);
            let zone = match z % 4 {
                0 => None,
                1 => Some("a"),
                2 => Some("b"),
                _ => Some("c"),
            };
            lease.set_zone(zone.map(str::to_owned));
            lease.set_roles([ROLE_SEARCH.to_owned()]);
            lease
        })
        .collect()
}

fn with_class(mut leases: Vec<NodeLease>, node: &str, class: DiskClass) -> Vec<NodeLease> {
    for lease in &mut leases {
        if lease.node_id == node {
            lease.disk = class;
        }
    }
    leases
}

/// The holders the gate asks for `shard` from writer `n0`.
fn asked(leases: &[NodeLease], rule: CopyRule, shard: i32) -> Vec<String> {
    let writer = WriterCopy::Node("n0");
    let key = ShardKey::new("logs", shard);
    let order = ranked(key, rule, writer, (leases, "n0"), NOW);
    holders_to_ask_with(rule, writer, &order, &[], leases, NOW)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

proptest! {
    // docs/specs/ebs-disk-weights AC-5
    #[test]
    fn ok_and_low_nodes_rank_as_every_node_did(
        zones in proptest::collection::vec(any::<u8>(), 2..24),
        low in proptest::collection::vec(any::<bool>(), 24),
        copies in 1usize..5,
        spread in 1usize..5,
        regional in any::<bool>(),
        shard in 0i32..64,
    ) {
        let rule = CopyRule::new(copies, spread.min(copies)).unwrap();
        let plain = fleet(&zones);
        let mut mixed = plain.clone();
        for (lease, low) in mixed.iter_mut().zip(&low) {
            if *low {
                lease.disk = DiskClass::Low;
            }
        }
        let writer = if regional { WriterCopy::Regional } else { WriterCopy::Node("n0") };
        let excluded = if regional { "" } else { "n0" };
        let key = ShardKey::new("logs", shard);
        prop_assert_eq!(
            ranked(key, rule, writer, (&mixed, excluded), NOW),
            ranked(key, rule, writer, (&plain, excluded), NOW)
        );
        prop_assert_eq!(
            peer_candidates(key, rule, writer, (&mixed, "n1"), NOW),
            peer_candidates(key, rule, writer, (&plain, "n1"), NOW)
        );
        // One tier for all is the shared reader order, ramp included.
        let ramp = RampConfig { min_ms: 30_000, max_ms: 300_000 };
        for limit in [1, 3, plain.len()] {
            for at in [0, NOW] {
                prop_assert_eq!(
                    readers_tiered_at(key, &plain, ROLE_SEARCH, limit, (ramp, at), |_| Some(3)),
                    readers_for_at(key, &plain, ROLE_SEARCH, limit, ramp, at)
                );
            }
        }
    }

    // docs/specs/ebs-peer-reads AC-1, with disk classes
    #[test]
    fn the_gates_holders_stay_among_the_readers_peers_whatever_the_disks(
        zones in proptest::collection::vec(any::<u8>(), 2..24),
        disks in proptest::collection::vec(0u8..4, 24),
        copies in 1usize..5,
        spread in 1usize..5,
        shard in 0i32..64,
    ) {
        let rule = CopyRule::new(copies, spread.min(copies)).unwrap();
        let mut leases = fleet(&zones);
        for (lease, d) in leases.iter_mut().zip(&disks) {
            lease.disk = DiskClass::from_wire(i64::from(*d));
        }
        let key = ShardKey::new("logs", shard);
        let writer = WriterCopy::Node("n0");
        let peers = peer_candidates(key, rule, writer, (&leases, "nobody"), NOW);
        for holder in asked(&leases, rule, shard) {
            prop_assert!(peers.contains(&holder.as_str()), "{holder} not in {peers:?}");
        }
        let order = ranked(key, rule, writer, (&leases, "n0"), NOW);
        for node in &order {
            let lease = leases.iter().find(|l| l.node_id == *node).unwrap();
            prop_assert!(lease.disk != DiskClass::Flood, "{node} is at flood stage");
        }
    }
}

// docs/specs/ebs-disk-weights AC-6
#[test]
fn a_high_node_moves_only_the_shards_it_was_asked_for() {
    // Twelve nodes over three zones; the writer n0 is in zone a.
    let zones: Vec<u8> = (0..12u8).map(|i| 1 + i % 3).collect();
    let rule = CopyRule::default();
    let before = fleet(&zones);
    let after = with_class(before.clone(), "n4", DiskClass::High);
    let mut moved = 0;
    for shard in 0..1_000 {
        let was = asked(&before, rule, shard);
        let now = asked(&after, rule, shard);
        if was.contains(&"n4".to_owned()) {
            assert!(!now.contains(&"n4".to_owned()), "shard {shard}: {now:?}");
            moved += 1;
        } else {
            assert_eq!(was, now, "shard {shard} did not ask n4");
        }
    }
    assert!(moved > 0, "n4 was asked for some shards");
}

// docs/specs/ebs-disk-weights AC-6
#[test]
fn a_high_node_is_still_asked_when_only_it_meets_the_zone_rule() {
    // Zone b has one node: n1.
    let leases = with_class(fleet(&[1, 2, 1, 1, 1, 1]), "n1", DiskClass::High);
    let rule = CopyRule::new(2, 2).unwrap();
    for shard in 0..50 {
        assert!(
            asked(&leases, rule, shard).contains(&"n1".to_owned()),
            "shard {shard}"
        );
    }
}

// docs/specs/ebs-disk-weights AC-6
#[test]
fn a_cut_of_high_nodes_still_reaches_an_ok_node_beyond_it() {
    let leases = fleet(&[1; 20]);
    let rule = CopyRule::new(2, 1).unwrap();
    let key = ShardKey::new("logs", 7);
    let writer = WriterCopy::Regional;
    let cut = ranked(key, rule, writer, (&leases, ""), NOW);
    assert!(cut.len() < leases.len(), "the ranking is cut: {cut:?}");
    let mut full = leases.clone();
    for node in &cut {
        full = with_class(full, node, DiskClass::High);
    }
    let order = ranked(key, rule, writer, (&full, ""), NOW);
    assert!(!cut.contains(&order[0]), "{} was in the cut", order[0]);
    let picked = holders_to_ask_with(rule, writer, &order, &[], &full, NOW);
    assert!(picked.iter().all(|n| !cut.contains(n)), "{picked:?}");
}

// docs/specs/ebs-disk-weights AC-6, AC-7
#[test]
fn a_demoted_node_is_not_picked_again_but_readers_still_ask_it() {
    for class in [DiskClass::High, DiskClass::Flood] {
        demoted_holders_stay_peers(class);
    }
}

fn demoted_holders_stay_peers(class: DiskClass) {
    let zones: Vec<u8> = (0..12u8).map(|i| 1 + i % 3).collect();
    let rule = CopyRule::default();
    let before = fleet(&zones);
    let mut held = 0;
    for shard in 0..200 {
        let was = asked(&before, rule, shard);
        let Some(holder) = was.first() else { continue };
        let after = with_class(before.clone(), holder, class);
        assert!(
            !asked(&after, rule, shard).contains(holder),
            "shard {shard}"
        );
        let key = ShardKey::new("logs", shard);
        let peers = peer_candidates(key, rule, WriterCopy::Node("n0"), (&after, "n9"), NOW);
        if holder != "n9" {
            assert!(peers.contains(&holder.as_str()), "shard {shard}: {peers:?}");
            held += 1;
        }
    }
    assert!(held > 0);
}

// docs/specs/ebs-disk-weights AC-7
#[test]
fn when_only_flood_nodes_meet_the_zone_rule_nobody_there_is_asked() {
    // Zone b's only node is at flood stage: the gate asks in zone a alone
    // and ends short.
    let leases = with_class(fleet(&[1, 2, 1, 1]), "n1", DiskClass::Flood);
    let rule = CopyRule::new(2, 2).unwrap();
    for shard in 0..50 {
        let picked = asked(&leases, rule, shard);
        assert!(!picked.contains(&"n1".to_owned()), "shard {shard}");
    }
}

// docs/specs/ebs-peer-reads AC-1, with disk classes
#[test]
fn readers_ask_next_the_gates_own_ranking_where_its_substitutes_come_from() {
    let zones: Vec<u8> = (0..12u8).map(|i| 1 + i % 3).collect();
    let rule = CopyRule::default();
    let writer = WriterCopy::Node("n0");
    for high in ["n2", "n5", "n7"] {
        let leases = with_class(fleet(&zones), high, DiskClass::High);
        for shard in 0..200 {
            let key = ShardKey::new("logs", shard);
            let order = ranked(key, rule, writer, (&leases, "n0"), NOW);
            let first = holders_to_ask_with(rule, writer, &order, &[], &leases, NOW);
            let peers = peer_candidates(key, rule, writer, (&leases, "nobody"), NOW);
            let next = order.iter().filter(|n| !first.contains(n)).take(PEER_TAIL);
            for node in next {
                assert!(
                    peers.contains(node),
                    "shard {shard}: {node} not in {peers:?}"
                );
            }
        }
    }
}
