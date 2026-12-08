//! docs/specs/ebs-peer-reads AC-1: the peers a reader asks for a shard's
//! extents always include every holder the writer's gate asks over the
//! same leases, and never the reader.

use oss_cluster::copies::{CopyRule, WriterCopy, holders_to_ask_with, peer_candidates, ranked};
use oss_cluster::placement::{ROLE_SEARCH, ShardKey};
use oss_format::NodeLease;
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

proptest! {
    // docs/specs/ebs-peer-reads AC-1
    #[test]
    fn the_gates_holders_are_among_the_readers_peers(
        zones in proptest::collection::vec(any::<u8>(), 2..24),
        copies in 1usize..5,
        spread in 1usize..5,
        writer_pick in any::<usize>(),
        reader_pick in any::<usize>(),
        regional in any::<bool>(),
        shard in 0i32..64,
    ) {
        let rule = CopyRule::new(copies, spread.min(copies)).unwrap();
        let leases = fleet(&zones);
        let writer_id = leases[writer_pick.checked_rem(leases.len()).unwrap()].node_id.clone();
        let reader = leases[reader_pick.checked_rem(leases.len()).unwrap()].node_id.clone();
        let writer = if regional { WriterCopy::Regional } else { WriterCopy::Node(&writer_id) };
        let excluded = if regional { "" } else { writer_id.as_str() };
        let key = ShardKey::new("logs", shard);
        let order = ranked(key, rule, writer, (&leases, excluded), NOW);
        let asked = holders_to_ask_with(rule, writer, &order, &[], &leases, NOW);
        let peers = peer_candidates(key, rule, writer, (&leases, &reader), NOW);
        prop_assert!(!peers.contains(&reader.as_str()));
        for holder in asked.iter().filter(|h| **h != reader) {
            prop_assert!(peers.contains(holder), "{holder} not in {peers:?}");
        }
        if !regional {
            prop_assert!(!peers.contains(&writer_id.as_str()), "the writer node");
        }
    }
}

// docs/specs/ebs-peer-reads AC-1
#[test]
fn the_next_two_of_the_ranking_follow_the_holders() {
    let leases = fleet(&[1, 1, 1, 1, 1, 1]);
    let rule = CopyRule::new(2, 1).unwrap();
    let key = ShardKey::new("logs", 3);
    let order = ranked(key, rule, WriterCopy::Regional, (&leases, ""), NOW);
    let peers = peer_candidates(key, rule, WriterCopy::Regional, (&leases, "nobody"), NOW);
    assert_eq!(peers, order[..3].to_vec(), "one holder, then two more");
}
