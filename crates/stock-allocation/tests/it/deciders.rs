//! Differential tests: every decision Java 3.10.0's deciders made over
//! the recorded states (`tests/fixtures/deciders.txt`, see its README),
//! with and without debugging, is the same here.

use oss_stock_allocation::{
    ClusterInfo, Copy, DebugMode, Deciders, Decision, DelayClock, RoutingAllocation, RoutingNodes,
    ShardId,
};
use oss_stock_cluster_state::customs::registry;
use oss_stock_cluster_state::wire::settings::Settings;
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_transport::version::WireVersion;

use crate::support::hex;

/// One recorded question and Java's answers.
struct Ask {
    op: String,
    index: String,
    shard: i32,
    pos: usize,
    node: String,
    off: String,
    on: String,
    parts: Vec<String>,
}

fn cases() -> Vec<(String, ClusterState, ClusterInfo, Vec<Ask>)> {
    let registry: CustomRegistry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let mut cases = Vec::new();
    let mut current: Option<(String, Option<ClusterState>, ClusterInfo, Vec<Ask>)> = None;
    for line in include_str!("../fixtures/deciders.txt").lines() {
        let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "case" => current = Some((rest.to_owned(), None, ClusterInfo::default(), Vec::new())),
            "before" => {
                current.as_mut().unwrap().1 =
                    Some(ClusterState::from_bytes(&hex(rest), &ctx).unwrap());
            }
            "info" => {
                let case = current.as_mut().unwrap();
                crate::support::read_info(rest, case.1.as_ref().unwrap(), &mut case.2);
            }
            "a" => {
                let f: Vec<&str> = rest.split(' ').collect();
                current.as_mut().unwrap().3.push(Ask {
                    op: f[0].to_owned(),
                    index: f[1].to_owned(),
                    shard: f[2].parse().unwrap(),
                    pos: f[3].parse().unwrap_or(0),
                    node: f[4].to_owned(),
                    off: f[5].to_owned(),
                    on: f[6].to_owned(),
                    parts: Vec::new(),
                });
            }
            "d" => current
                .as_mut()
                .unwrap()
                .3
                .last_mut()
                .unwrap()
                .parts
                .push(rest.to_owned()),
            "end" => {
                let (name, state, info, asks) = current.take().unwrap();
                cases.push((name, state.unwrap(), info, asks));
            }
            other => panic!("unknown line {other}"),
        }
    }
    cases
}

fn answer(
    ask: &Ask,
    (state, info): (&ClusterState, &ClusterInfo),
    nodes: &RoutingNodes,
    deciders: &Deciders,
    debug: DebugMode,
    ignore_disable: bool,
) -> oss_stock_allocation::Decision {
    let mut round =
        RoutingAllocation::new(nodes, state, &Settings::default(), 0).with_cluster_info(info);
    round.set_debug(debug);
    round.set_ignore_disable(ignore_disable);
    let node = || nodes.node(&ask.node).unwrap();
    let index = || state.metadata.indices.get(&ask.index).unwrap();
    let result = match ask.op.as_str() {
        "round_rebalance" => deciders.can_rebalance(&round),
        "move_any" => deciders.can_move_any_shard(&round),
        "any_to_node" => deciders.can_allocate_any_shard_to_node(node(), &round),
        "index_on" => deciders.can_allocate_index_on(index(), node(), &round),
        "expand" => {
            deciders.should_auto_expand_to_node(index(), node().node.as_ref().unwrap(), &round)
        }
        op => {
            let table = state.routing_table.indices.get(&ask.index).unwrap();
            let routing = table.shards.get(&ask.shard).unwrap().shards[ask.pos].clone();
            let copy = Copy {
                shard: ShardId::new(&table.index, ask.shard),
                routing,
                unassigned_nanos: 0,
            };
            match op {
                "alone" => deciders.can_allocate(&copy, &round),
                "allocate" => deciders.can_allocate_on(&copy, node(), &round),
                "remain" => deciders.can_remain(&copy, node(), &round),
                "move_away" => deciders.can_move_away(&copy, &round),
                "rebalance" => deciders.can_rebalance_copy(&copy, &round),
                "force" => deciders.can_force_allocate_primary(&copy, node(), &round),
                other => panic!("op {other}"),
            }
        }
    };
    result.unwrap()
}

#[test]
fn every_recorded_decision_is_javas() {
    let cases = cases();
    assert!(cases.len() >= 48, "fixtures missing");
    let deciders = Deciders::stock();
    let mut failures = Vec::new();
    let mut asked = 0;
    for (name, state, info, asks) in &cases {
        let nodes = RoutingNodes::new(state, &DelayClock::new(), 0).unwrap();
        for ask in asks {
            asked += 1;
            let ignoring = name.ends_with("_ignoring_disable");
            let off = answer(
                ask,
                (state, info),
                &nodes,
                &deciders,
                DebugMode::Off,
                ignoring,
            );
            let on = answer(
                ask,
                (state, info),
                &nodes,
                &deciders,
                DebugMode::On,
                ignoring,
            );
            let parts: Vec<String> = on
                .parts()
                .iter()
                .map(|d| {
                    format!(
                        "{} {} {}",
                        d.label().unwrap_or("-"),
                        d.kind().name(),
                        d.explanation().unwrap_or("")
                    )
                })
                .collect();
            // Without debugging the first bare NO ends the composite, and
            // every other answer is the list of what the deciders said.
            let preempts = matches!(ask.op.as_str(), "move_any" | "any_to_node" | "move_away");
            let bare = off == Decision::NO || (preempts && off == Decision::THROTTLE);
            let stops = if preempts {
                off.kind().name() != "YES"
            } else {
                off.kind().name() == "NO"
            };
            let stopped = bare == stops && (bare || matches!(off, Decision::Multi(_)));
            if !stopped
                || off.kind().name() != ask.off
                || on.kind().name() != ask.on
                || parts != ask.parts
            {
                failures.push(format!(
                    "{name}: {} {}[{}] #{} on {}\n ours {} {} {parts:#?}\n java {} {} {:#?}",
                    ask.op,
                    ask.index,
                    ask.shard,
                    ask.pos,
                    ask.node,
                    off.kind().name(),
                    on.kind().name(),
                    ask.off,
                    ask.on,
                    ask.parts
                ));
            }
        }
    }
    assert!(asked > 2100, "only {asked} decisions read");
    assert!(
        failures.is_empty(),
        "{} of {asked} differ:\n{}",
        failures.len(),
        failures
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
