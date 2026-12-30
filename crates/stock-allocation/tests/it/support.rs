//! Reads `tests/fixtures/allocation.txt` (see its README) and puts states
//! in a form both sides can be compared in.

use std::collections::HashSet;

use oss_stock_allocation::ShardId;
use oss_stock_cluster_state::customs::registry;
use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_transport::version::WireVersion;

/// One recorded case.
pub struct Case {
    pub name: String,
    pub op: String,
    pub args: Vec<Vec<String>>,
    pub before: ClusterState,
    pub after: ClusterState,
    pub millis: (i64, i64),
}

pub fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

pub fn cases() -> Vec<Case> {
    let registry: CustomRegistry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let text = include_str!("../fixtures/allocation.txt");
    let mut cases = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let name = line.strip_prefix("case ").expect("a case").to_owned();
        let mut op = String::new();
        let mut args = Vec::new();
        let (mut before, mut after, mut millis) = (None, None, (0, 0));
        for line in lines.by_ref() {
            let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "op" => op = rest.to_owned(),
                "arg" => args.push(rest.splitn(6, ' ').map(str::to_owned).collect()),
                "before" => before = Some(ClusterState::from_bytes(&hex(rest), &ctx).unwrap()),
                "after" => after = Some(ClusterState::from_bytes(&hex(rest), &ctx).unwrap()),
                "millis" => {
                    let (a, b) = rest.split_once(' ').unwrap();
                    millis = (a.parse().unwrap(), b.parse().unwrap());
                }
                "end" => break,
                other => panic!("{name}: line {other}"),
            }
        }
        cases.push(Case {
            name,
            op,
            args,
            before: before.unwrap(),
            after: after.unwrap(),
            millis,
        });
    }
    cases
}

/// The shard `id` of the index named `name` in `state`.
pub fn shard(state: &ClusterState, name: &str, id: &str) -> ShardId {
    let index = &state.routing_table.indices.get(name).unwrap().index;
    ShardId::new(
        &Index {
            name: index.name.clone(),
            uuid: index.uuid.clone(),
        },
        id.parse().unwrap(),
    )
}

/// Every allocation id `state` names, in its table and in-sync sets.
pub fn known_ids(state: &ClusterState) -> HashSet<String> {
    let mut ids = HashSet::new();
    for (_, table) in state.routing_table.indices.iter() {
        for (_, shard) in table.shards.iter() {
            for copy in &shard.shards {
                if let Some(a) = &copy.allocation_id {
                    ids.insert(a.id.clone());
                    ids.extend(a.relocation_id.clone());
                }
            }
        }
    }
    for (_, index) in state.metadata.indices.iter() {
        for (_, set) in index.in_sync_allocation_ids.iter() {
            ids.extend(set.as_slice().iter().cloned());
        }
    }
    ids
}

/// `state` with every allocation id not in `known` renamed `NEW`, and
/// every wall time within `millis` set to 0: what a round draws at random
/// or reads off the clock.
pub fn normalized(
    state: &ClusterState,
    known: &HashSet<String>,
    millis: (i64, i64),
) -> ClusterState {
    let fresh = |id: &mut String| {
        if !known.contains(id.as_str()) {
            *id = "NEW".to_owned();
        }
    };
    let mut state = state.clone();
    let names: Vec<String> = state.routing_table.indices.keys().cloned().collect();
    for name in &names {
        let mut table = state
            .routing_table
            .indices
            .get(name)
            .unwrap()
            .as_ref()
            .clone();
        let numbers: Vec<i32> = table.shards.keys().copied().collect();
        for number in numbers {
            let mut shard = table.shards.get(&number).unwrap().clone();
            for copy in &mut shard.shards {
                if let Some(a) = &mut copy.allocation_id {
                    fresh(&mut a.id);
                    if let Some(r) = &mut a.relocation_id {
                        fresh(r);
                    }
                }
                if let Some(info) = &mut copy.unassigned_info
                    && (millis.0..=millis.1).contains(&info.unassigned_time_millis)
                {
                    info.unassigned_time_millis = 0;
                }
            }
            table.shards.insert(number, shard);
        }
        state
            .routing_table
            .indices
            .insert(name.clone(), std::sync::Arc::new(table));
    }
    let names: Vec<String> = state.metadata.indices.keys().cloned().collect();
    for name in &names {
        let mut index = state.metadata.indices.get(name).unwrap().as_ref().clone();
        let numbers: Vec<i32> = index.in_sync_allocation_ids.keys().copied().collect();
        for number in numbers {
            let mut ids = index
                .in_sync_allocation_ids
                .get(&number)
                .unwrap()
                .as_slice()
                .to_vec();
            ids.iter_mut().for_each(fresh);
            index
                .in_sync_allocation_ids
                .insert(number, oss_stock_cluster_state::Set::from_vec(ids));
        }
        state
            .metadata
            .indices
            .insert(name.clone(), std::sync::Arc::new(index));
    }
    state
}
