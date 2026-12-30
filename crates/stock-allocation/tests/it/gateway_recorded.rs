//! Differential tests of the gateway allocators: each scenario Java
//! 3.10.0's batch gateway allocator recorded (`tests/fixtures/gateway.txt`)
//! replays here through one [`GatewayCache`], with the same batch ids, the
//! same fetches, the same answers handed back and the same next states.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oss_stock_allocation::{
    AllocationIds, AllocationService, DelayClock, Fetch, FetchAnswer, GatewayCache, Host, Lcg,
    SequenceIds,
};
use oss_stock_cluster_state::customs::registry;
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_stock_wire::gateway::{NodeGatewayStartedShardsBatch, NodeStoreFilesMetadataBatch};
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use crate::recorded::{clock_of, differences, outcome_of};
use crate::support::{Case, DRAW_SEED, hex};

/// One recorded step: a call on the service, or answers handed back.
struct Step {
    /// The call; an answer step's states are its scenario's first ones.
    case: Case,
    batches: Vec<String>,
    fetches: Vec<String>,
    reroutes: u32,
}

/// The first recorded state, standing in where a step has none.
fn read_first() -> ClusterState {
    let registry: CustomRegistry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let text = include_str!("../fixtures/gateway.txt");
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("before "))
        .unwrap();
    ClusterState::from_bytes(&hex(line), &ctx).unwrap()
}

fn steps() -> Vec<Step> {
    let registry: CustomRegistry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let read = |text: &str| ClusterState::from_bytes(&hex(text), &ctx).unwrap();
    let mut steps: Vec<Step> = Vec::new();
    let mut lines = include_str!("../fixtures/gateway.txt").lines();
    while let Some(line) = lines.next() {
        let name = line.strip_prefix("case ").expect("a case").to_owned();
        let placeholder = steps.last().map(|s| s.case.after.clone());
        let mut step = Step {
            case: Case {
                name,
                op: String::new(),
                args: Vec::new(),
                before: placeholder.clone().unwrap_or_else(read_first),
                after: placeholder.unwrap_or_else(read_first),
                millis: (0, 0),
                info: Default::default(),
            },
            batches: Vec::new(),
            fetches: Vec::new(),
            reroutes: 0,
        };
        for line in lines.by_ref() {
            let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
            let case = &mut step.case;
            match key {
                "op" => case.op = rest.to_owned(),
                "arg" => case
                    .args
                    .push(rest.splitn(6, ' ').map(str::to_owned).collect()),
                "before" => case.before = read(rest),
                "after" => case.after = read(rest),
                "millis" => {
                    let (a, b) = rest.split_once(' ').unwrap();
                    case.millis = (a.parse().unwrap(), b.parse().unwrap());
                }
                "batch" => step.batches.push(rest.to_owned()),
                // The call's number is where answers find it, not part of it.
                "fetch" => {
                    let f: Vec<&str> = rest.split(' ').collect();
                    step.fetches
                        .push(format!("{} {} {} {}", f[0], f[1], f[3], f[4]));
                }
                "reroutes" => step.reroutes = rest.parse().unwrap(),
                "end" => break,
                other => panic!("{}: line {other}", case.name),
            }
        }
        steps.push(step);
    }
    steps
}

/// Batch ids handed out in the order the recording drew them.
#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<VecDeque<String>>>, Arc<AtomicUsize>);

impl AllocationIds for Recorded {
    fn next_id(&mut self) -> String {
        // An id Java never drew shows up as a batch no recording names.
        self.0.lock().unwrap().pop_front().unwrap_or_else(|| {
            self.1.fetch_add(1, Ordering::Relaxed);
            "unrecorded".into()
        })
    }
}

/// The fetches of one round as the recording writes them: one line per
/// batch and kind, its nodes in order, then its shards.
fn lines_of(fetches: &[Fetch]) -> Vec<String> {
    let mut lines: Vec<(String, String, Vec<String>, String)> = Vec::new();
    for f in fetches {
        let kind = format!("{:?}", f.kind).to_lowercase();
        let shards = f
            .shards
            .iter()
            .map(|(s, path)| format!("{}/{}/{}={path}", s.index.name, s.index.uuid, s.id))
            .collect::<Vec<_>>()
            .join(",");
        match lines.iter_mut().find(|l| l.0 == kind && l.1 == f.batch) {
            Some(l) => {
                assert_eq!(l.3, shards, "one batch asks every node the same");
                l.2.push(f.node.clone());
            }
            None => lines.push((kind, f.batch.clone(), vec![f.node.clone()], shards)),
        }
    }
    lines
        .into_iter()
        .map(|(kind, batch, nodes, shards)| format!("{kind} {batch} {} {shards}", nodes.join(",")))
        .collect()
}

/// Replays every scenario; the differences found, one line each.
fn replay(steps: &[Step]) -> Vec<String> {
    let service = AllocationService::new(Default::default());
    let mut failures = Vec::new();
    let mut scenario = String::new();
    let ids = Recorded::default();
    let mut cache = GatewayCache::new(64 << 20, Box::new(SequenceIds::new("unused-")));
    // Each recorded call's fetches, by the call's number in its scenario.
    let mut calls: Vec<Vec<Fetch>> = Vec::new();
    for step in steps {
        let case = &step.case;
        let (name, _) = case.name.split_once('/').unwrap();
        if name != scenario {
            scenario = name.to_owned();
            ids.0.lock().unwrap().clear();
            cache = GatewayCache::new(64 << 20, Box::new(ids.clone()));
            calls.clear();
        }
        let mut fail = |what: String| failures.push(format!("{}: {what}", case.name));
        if case.op == "answer" {
            let mut asks = Vec::new();
            let call = &calls[case.args[0][1].parse::<usize>().unwrap()];
            for arg in &case.args[1..] {
                let (node, answer) = match arg[0].as_str() {
                    "node" => {
                        let answer =
                            NodeGatewayStartedShardsBatch::read(&mut Input::new(&hex(&arg[1])))
                                .unwrap();
                        (answer.node.id.clone(), FetchAnswer::Started(answer))
                    }
                    "store" => {
                        let answer =
                            NodeStoreFilesMetadataBatch::read(&mut Input::new(&hex(&arg[1])))
                                .unwrap();
                        (answer.node.id.clone(), FetchAnswer::Store(answer))
                    }
                    "failed" => (
                        arg[1].clone(),
                        FetchAnswer::Failed {
                            retryable: arg[2] == "1",
                        },
                    ),
                    other => panic!("{}: arg {other}", case.name),
                };
                let fetch = call
                    .iter()
                    .find(|f| f.node == node)
                    .expect("the node was asked");
                // The same answer handed to another node's fetch is dropped.
                if let Some(other) = call.iter().find(|f| f.node != node)
                    && !matches!(answer, FetchAnswer::Failed { .. })
                    && cache.answer(other, answer.clone())
                {
                    fail(format!("{node}'s answer was kept for {}", other.node));
                }
                asks.push(cache.answer(fetch, answer));
            }
            // Java answers the call once; here each node's answer says it.
            if asks.iter().any(|a| *a != (step.reroutes > 0)) {
                fail(format!(
                    "asks to reroute: ours {asks:?}, java {}",
                    step.reroutes
                ));
            }
            continue;
        }
        ids.0.lock().unwrap().extend(step.batches.iter().cloned());
        let clock = clock_of(case);
        let delays = DelayClock::new();
        let mut host = Host {
            delays: &delays,
            clock: &clock,
            ids: &mut SequenceIds::new("rust-new-"),
            random: &mut Lcg::new(DRAW_SEED),
            gateway: &mut cache,
            cluster_info: oss_stock_allocation::ClusterInfo::empty(),
        };
        let outcome = outcome_of(&service, case, &mut host);
        if !ids.0.lock().unwrap().is_empty() {
            fail(format!(
                "drew fewer batch ids than java's {:?}",
                step.batches
            ));
        }
        if ids.1.swap(0, Ordering::Relaxed) > 0 {
            fail("drew more batch ids than java".into());
        }
        let ours = lines_of(&outcome.fetches);
        if ours != step.fetches {
            fail(format!(
                "fetches\n ours {ours:#?}\n java {:#?}",
                step.fetches
            ));
        }
        if outcome.reroute != (step.reroutes > 0) {
            fail(format!(
                "asks to reroute: ours {}, java {}",
                outcome.reroute, step.reroutes
            ));
        }
        for line in &step.fetches {
            let batch = line.split(' ').nth(1).unwrap();
            calls.push(
                outcome
                    .fetches
                    .iter()
                    .filter(|f| f.batch == batch)
                    .cloned()
                    .collect(),
            );
        }
        let state = outcome.state.unwrap_or_else(|| case.before.clone());
        let after = Case {
            name: case.name.clone(),
            op: case.op.clone(),
            args: Vec::new(),
            before: case.before.clone(),
            after: case.after.clone(),
            millis: case.millis,
            info: Default::default(),
        };
        failures.extend(differences(&[after], |_| state.clone()));
    }
    failures
}

#[test]
fn every_recorded_gateway_step_matches_java() {
    let steps = steps();
    assert!(steps.len() >= 160, "fixtures missing");
    let failures = replay(&steps);
    assert!(
        failures.is_empty(),
        "{} differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
