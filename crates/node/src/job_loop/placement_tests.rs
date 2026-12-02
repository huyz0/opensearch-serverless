//! docs/specs/job-framework slice 6: which nodes read a registry shard, and
//! how evenly that spreads at 16, 64 and 128 nodes.

use super::placement::{shard_nodes, shards_of};

fn fleet(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("node-{i:03}")).collect()
}

fn refs(nodes: &[String]) -> Vec<&str> {
    nodes.iter().map(String::as_str).collect()
}

#[test]
fn a_shard_is_tried_by_the_claimers_highest_weighted_distinct_live_nodes() {
    let nodes = fleet(16);
    let live = refs(&nodes);
    for shard in 0..256 {
        let two = shard_nodes("alerting", shard, &live, 2);
        assert_eq!(two.len(), 2);
        assert_ne!(two[0], two[1]);
        // The first is the one claimer alone would pick.
        assert_eq!(shard_nodes("alerting", shard, &live, 1), [two[0]]);
    }
    assert_eq!(shard_nodes("alerting", 7, &live[..1], 2), [live[0]]);
    assert!(shard_nodes("alerting", 7, &[], 2).is_empty());
    assert!(shard_nodes("alerting", 7, &live, 0).is_empty());
}

#[test]
fn another_namespace_places_a_shard_elsewhere() {
    let nodes = fleet(16);
    let live = refs(&nodes);
    let moved = (0..256)
        .filter(|s| shard_nodes("alerting", *s, &live, 1) != shard_nodes("ad", *s, &live, 1))
        .count();
    assert!(moved > 200, "{moved}");
}

#[test]
fn a_node_leaving_moves_only_the_shards_it_held() {
    let nodes = fleet(32);
    let live = refs(&nodes);
    let gone = live[5];
    let rest: Vec<&str> = live.iter().copied().filter(|n| *n != gone).collect();
    for shard in 0..256 {
        let before = shard_nodes("alerting", shard, &live, 1);
        let after = shard_nodes("alerting", shard, &rest, 1);
        if before[0] != gone {
            assert_eq!(before, after, "shard {shard}");
        }
    }
}

/// The numbers the spec records (provisional: arithmetic, no store). With
/// 256 shards and two claimers a node reads about 512 / N shards; the busiest
/// node reads at most `SKEW` times the mean, and no shard is unread.
#[test]
fn the_spread_at_16_64_and_128_nodes_stays_within_the_bound() {
    for (n, bound) in [(16_usize, 1.35_f64), (64, 2.3), (128, 2.3)] {
        let nodes = fleet(n);
        let live = refs(&nodes);
        let mut held = vec![0_usize; n];
        for shard in 0..256 {
            for node in shard_nodes("alerting", shard, &live, 2) {
                let at = live.iter().position(|l| *l == node).expect("a live node");
                held[at] += 1;
            }
        }
        assert_eq!(held.iter().sum::<usize>(), 512);
        let mean = 512.0 / n as f64;
        let max = *held.iter().max().expect("nodes") as f64;
        let idle = held.iter().filter(|h| **h == 0).count();
        println!(
            "N={n}: mean {mean:.2} shards, max {max}, skew {:.2}, idle nodes {idle}",
            max / mean
        );
        assert!(max / mean <= bound, "N={n}: {} > {bound}", max / mean);
        // The shards a node reads are the ones that name it.
        let first = &live[0];
        let mine = shards_of("alerting", first, &live, 2);
        assert_eq!(mine.len(), held[0]);
    }
}
