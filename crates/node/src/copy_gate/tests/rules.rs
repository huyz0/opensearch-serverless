//! docs/specs/ebs-settings AC-9 and AC-10: the rule a shard's round takes.

use std::collections::BTreeMap;

use super::*;
use crate::copy_gate::Shape;

fn register(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn of(rule: CopyRule) -> (usize, usize) {
    (rule.min_copies(), rule.min_zones())
}

// docs/specs/ebs-settings AC-9
#[test]
fn the_shape_reads_the_cap_and_the_forced_zones() {
    assert_eq!(
        Shape::read(&register(&[])),
        Shape {
            cap: 8,
            zones: Some(2)
        },
        "defaults: no cap below 8, the cluster's min_zones"
    );
    let forced = register(&[
        ("serverless.copies.max", "3"),
        (
            "cluster.routing.allocation.awareness.force.zone.values",
            "a, b,,a ,c",
        ),
        ("serverless.copies.min_zones", "1"),
    ]);
    assert_eq!(
        Shape::read(&forced),
        Shape {
            cap: 3,
            zones: Some(3)
        },
        "three distinct forced values win over min_zones"
    );
    let other_attribute = register(&[
        ("cluster.routing.allocation.awareness.attributes", "rack"),
        (
            "cluster.routing.allocation.awareness.force.zone.values",
            "a,b,c",
        ),
        (
            "cluster.routing.allocation.awareness.force.rack.values",
            "r1,r2",
        ),
    ]);
    assert_eq!(
        Shape::read(&other_attribute).zones,
        Some(2),
        "the named attribute"
    );
    let blank = register(&[
        (
            "cluster.routing.allocation.awareness.force.zone.values",
            " , ",
        ),
        ("serverless.copies.max", "99"),
    ]);
    assert_eq!(
        Shape::read(&blank),
        Shape {
            cap: 8,
            zones: Some(2)
        },
        "no forced value, a refused cap"
    );
}

// docs/specs/ebs-settings AC-9
#[test]
fn an_index_count_is_cut_at_the_cap_and_zones_at_the_copies() {
    let cluster = CopyRule::new(2, 2).expect("rule");
    let shape = Shape {
        cap: 4,
        zones: Some(3),
    };
    assert_eq!(of(shape.rule(cluster, None)), (2, 2), "the cluster's count");
    assert_eq!(of(shape.rule(cluster, Some(1))), (1, 1));
    assert_eq!(of(shape.rule(cluster, Some(3))), (3, 3));
    assert_eq!(of(shape.rule(cluster, Some(7))), (4, 3), "cut at the cap");
    let unset = Shape::default();
    assert_eq!(
        of(unset.rule(cluster, Some(5))),
        (5, 2),
        "the config's zones"
    );
}

// docs/specs/ebs-settings AC-9
#[test]
fn a_round_takes_its_index_count_and_the_shape_in_force() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    let config = gates.config();
    assert_eq!(of(gate.rule(&config)), (2, 2), "nothing set");
    assert!(gates.set_index_copies(Box::new(|index, uuid| {
        (index == "logs" && uuid == "u1").then_some(3)
    })));
    assert!(!gates.set_index_copies(Box::new(|_, _| None)), "set once");
    assert_eq!(of(gate.rule(&config)), (3, 2));
    let other = gates.for_shard("logs", "u2", 0);
    assert_eq!(of(other.rule(&config)), (2, 2), "another index's uuid");
    gates.set_shape(Shape {
        cap: 1,
        zones: None,
    });
    assert_eq!(of(gate.rule(&config)), (1, 1), "the cap follows");
}

// docs/specs/ebs-settings AC-9
#[test]
fn a_gate_keeps_the_last_index_count_it_learnt_through_a_cache_miss() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let count = Arc::new(Mutex::new(Some(3)));
    let read = Arc::clone(&count);
    gates.set_index_copies(Box::new(move |_, _| *read.lock().unwrap()));
    let gate = gates.for_shard("logs", "u1", 0);
    let config = gates.config();
    assert_eq!(of(gate.rule(&config)), (3, 2));
    *count.lock().unwrap() = None;
    assert_eq!(of(gate.rule(&config)), (3, 2), "a miss keeps 3");
    *count.lock().unwrap() = Some(1);
    assert_eq!(of(gate.rule(&config)), (1, 1), "a new count is taken");
}

// docs/specs/ebs-settings AC-10
#[test]
fn a_drains_rule_never_drops_below_its_start_nor_what_it_asked_before() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let count = Arc::new(Mutex::new(Some(4)));
    let read = Arc::clone(&count);
    gates.set_index_copies(Box::new(move |_, _| *read.lock().unwrap()));
    assert!(gates.keep_floor());
    assert!(!gates.keep_floor(), "set once");
    let mut config = gates.config();
    assert_eq!(of(gates.for_shard("logs", "u1", 0).rule(&config)), (4, 2));
    // Each walk makes a new gate. The index lowers its count, the cluster
    // its count, cap and zones: the drain keeps 4 in 2 for that shard.
    *count.lock().unwrap() = Some(1);
    config.rule = CopyRule::new(1, 1).expect("rule");
    gates.set_config(config);
    gates.set_shape(Shape {
        cap: 1,
        zones: Some(1),
    });
    let next_walk = gates.for_shard("logs", "u1", 0);
    assert_eq!(of(next_walk.rule(&config)), (4, 2), "what it asked before");
    // A shard first asked about now takes the start's rule, uncut.
    let other = gates.for_shard("logs", "u1", 1);
    assert_eq!(of(other.rule(&config)), (2, 2), "the start's rule");
    // Raised: the higher count, kept from then on.
    *count.lock().unwrap() = Some(5);
    gates.set_shape(Shape::default());
    assert_eq!(of(other.rule(&config)), (5, 2));
    *count.lock().unwrap() = Some(1);
    assert_eq!(of(gates.for_shard("logs", "u1", 1).rule(&config)), (5, 2));
}
