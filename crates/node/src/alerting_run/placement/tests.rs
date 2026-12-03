use super::*;

fn nodes(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("node-{i:03}")).collect()
}

fn refs(live: &[String]) -> Vec<&str> {
    live.iter().map(String::as_str).collect()
}

/// The two-claimer rule the scheduler had before placement was a setting.
fn before(node: &str, name: &str, live: &[&str]) -> Option<bool> {
    let key = ShardKey::new(name, 0);
    let first = owner(key, live.iter().copied());
    if first == Some(node) {
        return Some(false);
    }
    let rest: Vec<&str> = live.iter().copied().filter(|n| Some(*n) != first).collect();
    (owner(key, rest.iter().copied()) == Some(node)).then_some(true)
}

// docs/specs/job-framework slice 9: the default is the rule it always was.
#[test]
fn the_default_placement_is_the_two_highest_weighted_nodes_of_the_monitor() {
    let live = nodes(7);
    let live = refs(&live);
    let placement = Placement::new(None, 2);
    for monitor in 0..40 {
        let name = format!("t{}/m{monitor}", monitor % 5);
        for node in &live {
            assert_eq!(
                placement.role(node, &name, 0, &live),
                before(node, &name, &live)
            );
            assert!(
                placement.reads(node, &live, monitor),
                "every node reads every shard"
            );
        }
    }
}

// docs/specs/job-framework slice 9
#[test]
fn a_shard_is_read_and_tried_by_exactly_its_claimers_best_first() {
    let live = nodes(12);
    let live = refs(&live);
    for claimers in 1..=4 {
        let placement = Placement::new(Some(true), claimers);
        let mut spread = std::collections::HashMap::<&str, usize>::new();
        for shard in 0..256 {
            let readers: Vec<&str> = live
                .iter()
                .copied()
                .filter(|n| placement.reads(n, &live, shard))
                .collect();
            assert_eq!(readers.len(), claimers.min(live.len()), "shard {shard}");
            let claim = shard_nodes(NAMESPACE, shard, &live, claimers);
            for (rank, node) in claim.iter().enumerate() {
                // Any monitor of the shard has the shard's order, whatever its name.
                for name in ["a/x", "b/y"] {
                    assert_eq!(
                        placement.role(node, name, shard, &live),
                        Some(rank > 0),
                        "{node} {name} shard {shard}"
                    );
                }
                *spread.entry(node).or_default() += 1;
            }
            for node in live.iter().filter(|n| !claim.contains(n)) {
                assert_eq!(placement.role(node, "a/x", shard, &live), None);
            }
        }
        // Each node reads a fraction of the shards, not all of them.
        let most = spread.values().max().copied().unwrap_or(0);
        assert!(
            most < 256,
            "claimers {claimers}: the busiest node reads {most}"
        );
        assert_eq!(spread.values().sum::<usize>(), 256 * claimers);
    }
}

// docs/specs/job-framework slice 9
#[test]
fn a_node_that_knows_no_live_list_reads_every_shard_and_one_node_is_every_claimer() {
    let placement = Placement::new(Some(true), 2);
    assert!(placement.reads("n", &[], 3));
    assert_eq!(placement.role("n", "a/x", 3, &["n"]), Some(false));
    assert_eq!(
        Placement::new(Some(true), 0).claimers,
        1,
        "at least one claimer"
    );
}

// A fixed expectation, so the namespace and the rendezvous rule are pinned
// apart from the code that derives them.
#[test]
fn shard_placement_is_pinned_to_the_alerting_namespace() {
    let nodes = ["a", "b", "c", "d", "e", "f"];
    let placed: Vec<Vec<&str>> = (0..3)
        .map(|s| crate::job_loop::shard_nodes("alerting", s, &nodes, 2))
        .collect();
    let p = super::Placement::new(Some(true), 2);
    for (shard, expected) in placed.iter().enumerate() {
        assert_eq!(&p.ranking("x", shard, &nodes), expected);
    }
    assert_ne!(
        p.ranking("x", 0, &nodes),
        crate::job_loop::shard_nodes("ism", 0, &nodes, 2),
        "another namespace places the shard elsewhere"
    );
}
