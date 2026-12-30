//! Differential tests: every case Java 3.10.0's `AllocationService`
//! recorded (`tests/fixtures/allocation.txt`) gives the same next state
//! here, up to the allocation ids a round draws and the wall clock.

use oss_stock_allocation::{
    AllocationService, Clock, CopyRef, DelayClock, FailedShard, Host, Outcome, StaleShard,
};

use crate::support::{Case, cases, host, known_ids, node_of, normalized, shard};

fn run(case: &Case) -> oss_stock_cluster_state::ClusterState {
    run_with(&AllocationService::routing_only(Default::default()), case)
}

/// The state `service` makes of the case's call.
pub fn run_with(service: &AllocationService, case: &Case) -> oss_stock_cluster_state::ClusterState {
    let clock = clock_of(case);
    let delays = DelayClock::new();
    let mut host = host(&delays, &clock);
    host.cluster_info = &case.info;
    let outcome = outcome_of(service, case, &mut host);
    outcome.state.unwrap_or_else(|| case.before.clone())
}

/// The clock a recorded call read: the wall time it started at.
pub fn clock_of(case: &Case) -> Clock {
    Clock {
        nanos: 1_000_000_000_000,
        millis: case.millis.0,
    }
}

/// What `service` makes of the case's call with `host`.
pub fn outcome_of(service: &AllocationService, case: &Case, host: &mut Host<'_>) -> Outcome {
    let state = &case.before;
    let outcome = match case.op.as_str() {
        "started" => {
            let started: Vec<CopyRef> = case
                .args
                .iter()
                .map(|a| CopyRef {
                    shard: shard(state, &a[1], &a[2]),
                    allocation_id: a[3].clone(),
                })
                .collect();
            service.apply_started_shards(state, &started, host)
        }
        "failed" => {
            let mut failed = Vec::new();
            let mut stale = Vec::new();
            for a in &case.args {
                let shard = shard(state, &a[1], &a[2]);
                if a[0] == "stale" {
                    stale.push(StaleShard {
                        shard,
                        allocation_id: a[3].clone(),
                    });
                } else {
                    failed.push(FailedShard {
                        copy: CopyRef {
                            shard,
                            allocation_id: a[3].clone(),
                        },
                        message: a[5].clone(),
                        failure: None,
                        mark_as_stale: a[4] == "1",
                        // The recorder's copy no longer in the table is on n4.
                        node: node_of(state, &a[3]).unwrap_or_else(|| "n4".into()),
                    });
                }
            }
            service.apply_failed_shards(state, &failed, &stale, host)
        }
        "dead" => service.disassociate_dead_nodes(state, host),
        "reroute" => service.reroute(state, host),
        other => panic!("{}: op {other}", case.name),
    };
    outcome.unwrap_or_else(|e| panic!("{}: {e}", case.name))
}

#[test]
fn every_recorded_round_makes_javas_next_state() {
    let cases = cases();
    assert!(cases.len() >= 37, "fixtures missing");
    let failures = differences(&cases, run);
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

/// Each case whose state `run` makes differs from Java's, with how.
pub fn differences(
    cases: &[Case],
    run: impl Fn(&Case) -> oss_stock_cluster_state::ClusterState,
) -> Vec<String> {
    let mut failures = Vec::new();
    for case in cases {
        let known = known_ids(&case.before);
        let ours = normalized(&run(case), &known, case.millis);
        let java = normalized(&case.after, &known, case.millis);
        if ours.routing_table != java.routing_table {
            failures.push(format!(
                "{}: routing\n ours {:#?}\n java {:#?}",
                case.name, ours.routing_table, java.routing_table
            ));
        } else if ours.metadata != java.metadata {
            let pick = |s: &oss_stock_cluster_state::ClusterState| {
                s.metadata
                    .indices
                    .iter()
                    .map(|(n, i)| {
                        (
                            n.clone(),
                            i.version,
                            i.in_sync_allocation_ids.clone(),
                            i.primary_terms.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            failures.push(format!(
                "{}: metadata\n ours {:?}\n java {:?}",
                case.name,
                pick(&ours),
                pick(&java)
            ));
        } else if ours != java {
            failures.push(format!("{}: elsewhere in the state", case.name));
        } else if wire_order(&ours) != wire_order(&java) {
            failures.push(format!(
                "{}: wire order\n ours {:#?}\n java {:#?}",
                case.name,
                wire_order(&ours),
                wire_order(&java)
            ));
        }
    }
    failures
}

/// What equality leaves out but the wire carries: each shard's copies and
/// each in-sync set in the order Java writes them.
fn wire_order(state: &oss_stock_cluster_state::ClusterState) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, table) in state.routing_table.indices.iter() {
        for (number, shard) in table.shards.iter() {
            let copies: Vec<String> = shard
                .shards
                .iter()
                .map(|c| format!("{:?}/{}", c.current_node_id, c.primary))
                .collect();
            lines.push(format!("{name}[{number}] {copies:?}"));
        }
    }
    for (name, index) in state.metadata.indices.iter() {
        for (number, ids) in index.in_sync_allocation_ids.iter() {
            lines.push(format!("{name}[{number}] in-sync {:?}", ids.as_slice()));
        }
    }
    lines
}

#[test]
fn every_recorded_round_keeps_javas_wire_order() {
    let cases = cases();
    let mut failures = Vec::new();
    for case in &cases {
        let known = known_ids(&case.before);
        let ours = wire_order(&normalized(&run(case), &known, case.millis));
        let java = wire_order(&normalized(&case.after, &known, case.millis));
        if ours != java {
            failures.push(format!("{}:\n ours {ours:#?}\n java {java:#?}", case.name));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn every_recorded_round_changes_something_java_saw() {
    // A case Java left alone could not catch a port that does nothing.
    let unchanged: Vec<String> = cases()
        .iter()
        .filter(|c| {
            let known = known_ids(&c.before);
            normalized(&c.before, &known, c.millis) == normalized(&c.after, &known, c.millis)
        })
        .map(|c| c.name.clone())
        .collect();
    assert_eq!(
        unchanged,
        vec!["fail_unknown_copy".to_owned(), "dead_none".to_owned()]
    );
}
