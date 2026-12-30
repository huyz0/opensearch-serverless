use oss_stock_cluster_state::Set;
use oss_stock_cluster_state::metadata::coordination::VotingConfigExclusion;
use oss_stock_leader::{improve_configuration, reconfigure};
use oss_stock_manager::has_quorum;
use oss_transport::node::DiscoveryNode;

use crate::rounds::{manager, node, with_nodes};

/// Live nodes, retired ids, the manager, the configuration, auto-shrink,
/// the configuration expected: `ReconfiguratorTests.testReconfigurationExamples`.
type Example = (
    &'static [&'static str],
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
    bool,
    &'static [&'static str],
);

const EXAMPLES: &[Example] = &[
    (&["a"], &[], "a", &["a"], true, &["a"]),
    (&["a", "b"], &[], "a", &["a"], true, &["a"]),
    (&["a", "b"], &[], "a", &["b"], true, &["a"]),
    (&["a", "b"], &[], "a", &["a", "c"], true, &["a"]),
    (&["a", "b"], &[], "a", &["a", "b"], true, &["a"]),
    (
        &["a", "b"],
        &[],
        "a",
        &["a", "b", "e"],
        true,
        &["a", "b", "e"],
    ),
    (&["a", "b", "c"], &[], "a", &["a"], true, &["a", "b", "c"]),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "c"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "c"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d", "e"],
        &[],
        "a",
        &["a", "b", "c"],
        true,
        &["a", "b", "c", "d", "e"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "e"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "e"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d", "e"],
        &[],
        "a",
        &["a", "f", "g"],
        true,
        &["a", "b", "c", "d", "e"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "c", "d", "e"],
        true,
        &["a", "b", "c"],
    ),
    (
        &["e", "a", "b", "c"],
        &[],
        "e",
        &["a", "b", "c", "d", "e"],
        true,
        &["a", "b", "e"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "c", "d", "e"],
        true,
        &["a", "b", "c"],
    ),
    (&["a"], &[], "a", &["a"], false, &["a"]),
    (&["a", "b"], &[], "a", &["a"], false, &["a"]),
    (&["a", "b"], &[], "a", &["a", "b"], false, &["a", "b"]),
    (&["a", "b", "c"], &[], "a", &["a"], false, &["a", "b", "c"]),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b"],
        false,
        &["a", "b", "c"],
    ),
    (
        &["a", "b"],
        &[],
        "a",
        &["a", "b", "e"],
        false,
        &["a", "b", "e"],
    ),
    (&["a", "b"], &[], "a", &["a", "c"], false, &["a", "b"]),
    (
        &["a", "b"],
        &[],
        "a",
        &["a", "b", "e"],
        false,
        &["a", "b", "e"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "c"],
        false,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "c"],
        false,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d", "e"],
        &[],
        "a",
        &["a", "b", "c"],
        false,
        &["a", "b", "c", "d", "e"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "e"],
        false,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "e"],
        false,
        &["a", "b", "c"],
    ),
    (
        &["a", "b", "c", "d", "e"],
        &[],
        "a",
        &["a", "f", "g"],
        false,
        &["a", "b", "c", "d", "e"],
    ),
    (
        &["a", "b", "c", "d"],
        &[],
        "a",
        &["a", "b", "c", "d", "e"],
        false,
        &["a", "b", "c", "d", "e"],
    ),
    (
        &["a", "b", "c"],
        &[],
        "a",
        &["a", "b", "c", "d", "e"],
        false,
        &["a", "b", "c", "d", "e"],
    ),
    (&["a", "b"], &["a"], "a", &["a"], true, &["b"]),
    (&["a", "b"], &["a"], "a", &["a"], false, &["b"]),
    (&["a", "b", "c"], &["a"], "a", &["a"], true, &["b"]),
    (
        &["a", "b", "c"],
        &["a"],
        "a",
        &["a", "b", "c"],
        true,
        &["b"],
    ),
    (&["a", "b", "c"], &["a"], "a", &["a"], false, &["b"]),
    (
        &["a", "b", "c"],
        &["a"],
        "a",
        &["a", "b", "c"],
        false,
        &["b", "c"],
    ),
    (
        &["a", "b", "c", "f"],
        &["c", "e", "f", "g"],
        "a",
        &["a", "c", "d", "e"],
        true,
        &["a"],
    ),
    (
        &["a", "b", "c", "f"],
        &["c", "e", "f", "g"],
        "a",
        &["a", "c", "d", "e"],
        false,
        &["a", "b"],
    ),
    (
        &["a", "b", "c", "f"],
        &["c", "e", "f", "g"],
        "a",
        &["a", "c", "d", "e", "h"],
        true,
        &["a", "b", "d"],
    ),
    (
        &["a", "b", "c", "f"],
        &["c", "e", "f", "g"],
        "a",
        &["a", "c", "d", "e", "h"],
        false,
        &["a", "b", "d"],
    ),
];

fn set(ids: &[&str]) -> Set<String> {
    Set::from_vec(ids.iter().map(|id| (*id).to_owned()).collect())
}

#[test]
fn the_java_reconfiguration_examples() {
    for &(live, retired, manager_id, config, auto_shrink, expected) in EXAMPLES {
        let nodes: Vec<DiscoveryNode> = live.iter().map(|id| manager(id)).collect();
        let live_refs: Vec<&DiscoveryNode> = nodes.iter().collect();
        let retired: Vec<String> = retired.iter().map(|id| (*id).to_owned()).collect();
        let got = reconfigure(&live_refs, &retired, manager_id, &set(config), auto_shrink);
        assert_eq!(
            got,
            set(expected),
            "live {live:?} retired {retired:?} manager {manager_id} config {config:?} auto {auto_shrink}"
        );
    }
}

#[test]
fn a_better_configuration_without_a_live_quorum_is_not_taken() {
    let a = manager("a");
    let got = reconfigure(&[&a], &[], "a", &set(&["b", "c", "d"]), true);
    assert_eq!(got, set(&["b", "c", "d"]));
}

#[test]
fn ineligible_live_nodes_neither_join_nor_count() {
    let nodes = [manager("a"), manager("b"), node("d", "d-eph", false)];
    let live: Vec<&DiscoveryNode> = nodes.iter().collect();
    assert_eq!(
        reconfigure(&live, &[], "a", &set(&["a"]), true),
        set(&["a"])
    );
    // Ineligible nodes in the configuration make no quorum of it.
    let nodes = [
        manager("a"),
        node("x", "x-eph", false),
        node("y", "y-eph", false),
    ];
    let live: Vec<&DiscoveryNode> = nodes.iter().collect();
    let config = set(&["a", "x", "y"]);
    assert_eq!(reconfigure(&live, &[], "a", &config, true), config);
    // A node listed twice counts once.
    let b = manager("b");
    let twice = [&nodes[0], &b, &b];
    assert_eq!(
        reconfigure(&twice, &[], "a", &set(&["a"]), true),
        set(&["a"])
    );
}

/// Live nodes, retired ids, auto-shrink, the configuration expected.
type Dynamic = (
    &'static [&'static str],
    &'static [&'static str],
    bool,
    &'static [&'static str],
);

/// `testDynamicSetting`'s examples, with each live node as the manager.
#[test]
fn the_java_dynamic_setting_examples() {
    let cases: [Dynamic; 4] = [
        (&["a", "b"], &[], true, &["a", "b", "c"]),
        (&["a", "b"], &[], false, &["a", "b", "c", "d", "e"]),
        (&["a", "b", "c"], &[], false, &["a", "b", "c", "d", "e"]),
        (&["a", "b", "c"], &["d"], false, &["a", "b", "c", "e"]),
    ];
    let config = set(&["a", "b", "c", "d", "e"]);
    for (live, retired, auto_shrink, expected) in cases {
        let nodes: Vec<DiscoveryNode> = live.iter().map(|id| manager(id)).collect();
        let refs: Vec<&DiscoveryNode> = nodes.iter().collect();
        let retired: Vec<String> = retired.iter().map(|id| (*id).to_owned()).collect();
        for manager_id in live {
            let got = reconfigure(&refs, &retired, manager_id, &config, auto_shrink);
            assert_eq!(
                got,
                set(expected),
                "{live:?} {retired:?} {manager_id} {auto_shrink}"
            );
        }
    }
}

/// `testAutoShrinking` and `testManualShrinking`, over every live subset,
/// initial configuration and live manager of seven nodes: the result
/// survives the loss of any nodes the Java's sizes allow, and has no
/// quorum when too few are live.
#[test]
fn every_configuration_of_seven_nodes_tolerates_the_java_losses() {
    const IDS: [&str; 7] = ["a", "b", "c", "d", "e", "f", "g"];
    let pick = |mask: u32| -> Vec<&str> {
        IDS.iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, id)| *id)
            .collect()
    };
    let nodes: Vec<DiscoveryNode> = IDS.iter().map(|id| manager(id)).collect();
    for auto_shrink in [true, false] {
        for live_mask in 1..128u32 {
            let live_ids = pick(live_mask);
            let live: Vec<&DiscoveryNode> = nodes
                .iter()
                .filter(|n| live_ids.contains(&n.id.as_str()))
                .collect();
            let n_live = live_ids.len();
            for config_mask in 1..128u32 {
                let config = set(&pick(config_mask));
                let n_config = config.len();
                let quorum = if auto_shrink {
                    (n_live / 2 + 1).max(if n_config < 3 { 1 } else { 2 })
                } else {
                    n_live.max(n_config) / 2 + 1
                };
                for manager_id in &live_ids {
                    let got = reconfigure(&live, &[], manager_id, &config, auto_shrink);
                    let has = |ids: &[&str]| has_quorum(&got, |id| ids.contains(&id));
                    if quorum > n_live {
                        assert!(!has(&live_ids), "{live_ids:?} {config:?} {auto_shrink}");
                        continue;
                    }
                    for sub_mask in 1..128u32 {
                        let sub = pick(sub_mask);
                        if sub_mask & !live_mask == 0 && sub.len() == quorum {
                            assert!(has(&sub), "{live_ids:?} {config:?} {sub:?} {auto_shrink}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn the_configuration_follows_the_voters_and_retires_excluded_and_ineligible_nodes() {
    let mut state = with_nodes(5, &[manager("a"), manager("b"), manager("c")]);
    state.metadata.coordination.last_accepted = set(&["a"]);
    state.metadata.coordination.last_committed = set(&["a"]);
    let a = manager("a");
    // Every node voted: all three.
    let next = improve_configuration(&state, &a, |_| true, true).unwrap();
    assert_eq!(
        next.metadata.coordination.last_accepted,
        set(&["a", "b", "c"])
    );
    assert_eq!(next.metadata.coordination.last_committed, set(&["a"]));
    // Only this one voted: unchanged.
    assert!(improve_configuration(&state, &a, |n| n.id == "a", true).is_none());
    // Another attribute set to true does not make a zen1 node.
    let mut flagged = manager("c");
    flagged
        .attributes
        .push(("hot".to_owned(), "true".to_owned()));
    state.nodes.nodes.insert("c".to_owned(), flagged);
    let next = improve_configuration(&state, &a, |_| true, true).unwrap();
    assert_eq!(
        next.metadata.coordination.last_accepted,
        set(&["a", "b", "c"])
    );
    // A zen1 node does not count.
    let mut zen1 = manager("c");
    zen1.attributes.push(("zen1".to_owned(), "true".to_owned()));
    state.nodes.nodes.insert("c".to_owned(), zen1);
    assert!(improve_configuration(&state, &a, |_| true, true).is_none());
    // An excluded node leaves the configuration.
    let mut state = with_nodes(5, &[manager("a"), manager("b"), manager("c")]);
    state.metadata.coordination.last_accepted = set(&["a", "b", "c"]);
    state.metadata.coordination.exclusions = Set::from_vec(vec![VotingConfigExclusion {
        node_id: "c".to_owned(),
        node_name: "c".to_owned(),
    }]);
    let next = improve_configuration(&state, &a, |_| true, true).unwrap();
    assert_eq!(next.metadata.coordination.last_accepted, set(&["a"]));
    // A node no longer eligible, still in a configuration, retires too.
    let mut state = with_nodes(5, &[manager("a"), manager("b"), node("c", "c-eph", false)]);
    state.metadata.coordination.last_accepted = set(&["a", "b", "c"]);
    state.metadata.coordination.last_committed = set(&["a", "b", "c"]);
    let next = improve_configuration(&state, &a, |_| true, false).unwrap();
    assert_eq!(
        next.metadata.coordination.last_accepted,
        set(&["a", "b"]).clone()
    );
}
