//! Reads `tests/fixtures/allocation.txt` (see its README) and puts states
//! in a form both sides can be compared in.

use std::collections::HashSet;

use oss_stock_allocation::{Clock, DelayClock, GatewayCache, Host, Lcg, SequenceIds, ShardId};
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
    /// The disk usages and shard sizes the recorded call saw.
    pub info: oss_stock_allocation::ClusterInfo,
}

pub fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

pub fn cases() -> Vec<Case> {
    cases_in(include_str!("../fixtures/allocation.txt"))
}

/// The cases a recording file holds.
pub fn cases_in(text: &str) -> Vec<Case> {
    let registry: CustomRegistry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let mut cases = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let name = line.strip_prefix("case ").expect("a case").to_owned();
        let mut op = String::new();
        let mut args = Vec::new();
        let (mut before, mut after, mut millis) = (None, None, (0, 0));
        let mut info = oss_stock_allocation::ClusterInfo::default();
        for line in lines.by_ref() {
            let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "op" => op = rest.to_owned(),
                "arg" => args.push(rest.splitn(6, ' ').map(str::to_owned).collect()),
                "before" => before = Some(ClusterState::from_bytes(&hex(rest), &ctx).unwrap()),
                "info" => read_info(rest, before.as_ref().unwrap(), &mut info),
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
            info,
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

/// What a round borrows from its host, with fresh ids and the recorder's
/// draws (each call leaks its small id and draw sources, as tests may).
pub fn host<'h>(delays: &'h DelayClock, clock: &'h Clock) -> Host<'h> {
    Host {
        delays,
        clock,
        ids: Box::leak(Box::new(SequenceIds::new("rust-new-"))),
        random: Box::leak(Box::new(Lcg::new(DRAW_SEED))),
        gateway: Box::leak(Box::new(GatewayCache::new(
            64 << 20,
            Box::new(SequenceIds::new("batch-")),
        ))),
        cluster_info: oss_stock_allocation::ClusterInfo::empty(),
    }
}

/// The seed the recorder's stand-in randomness starts every call from.
pub const DRAW_SEED: u64 = 42;

/// The node a copy is on in `state`, found by its allocation id; a
/// relocation's target is on its source's relocating node.
pub fn node_of(state: &ClusterState, allocation_id: &str) -> Option<String> {
    state
        .routing_table
        .indices
        .iter()
        .flat_map(|(_, t)| t.shards.iter())
        .flat_map(|(_, s)| &s.shards)
        .find_map(|c| {
            let id = c.allocation_id.as_ref()?;
            if id.id == allocation_id {
                c.current_node_id.clone()
            } else if id.relocation_id.as_deref() == Some(allocation_id) {
                c.relocating_node_id.clone()
            } else {
                None
            }
        })
}

/// One `info` line of a case: a disk usage, a shard size, a copy's data
/// path or a reservation.
pub fn read_info(line: &str, state: &ClusterState, info: &mut oss_stock_allocation::ClusterInfo) {
    let f: Vec<&str> = line.split(' ').collect();
    let num = |i: usize| f[i].parse::<i64>().unwrap();
    let shard = |index: &str, id: &str| {
        let table = state.routing_table.indices.get(index).unwrap();
        (table, ShardId::new(&table.index, id.parse().unwrap()))
    };
    match f[0] {
        "least" | "most" => {
            let usage = oss_stock_allocation::DiskUsage {
                node_id: f[1].into(),
                node_name: f[1].into(),
                path: f[2].into(),
                total_bytes: num(3),
                free_bytes: num(4),
            };
            let map = if f[0] == "least" {
                &mut info.least_available
            } else {
                &mut info.most_available
            };
            map.insert(f[1].into(), usage);
        }
        "size" => {
            // `[index][id][p]` or `[index][id][r]`.
            let parts: Vec<&str> = f[1].trim_matches(['[', ']']).split("][").collect();
            let Some(table) = state.routing_table.indices.get(parts[0]) else {
                return;
            };
            let id = ShardId::new(&table.index, parts[1].parse().unwrap());
            let sizes = info.shard_sizes.entry(id).or_default();
            if parts[2] == "p" {
                sizes.primary = Some(num(2));
            } else {
                sizes.replica = Some(num(2));
            }
        }
        // The recorder drops paths of indices the case does not hold.
        "path" | "pathc" | "patht" if state.routing_table.indices.get(f[1]).is_none() => {}
        "path" | "pathc" | "patht" => {
            let (table, id) = shard(f[1], f[2]);
            let routing = table
                .shards
                .get(&id.id)
                .unwrap()
                .shards
                .iter()
                .find(|r| r.allocation_id.as_ref().is_some_and(|a| a.id == f[3]));
            let Some(routing) = routing else {
                return;
            };
            let copy = oss_stock_allocation::Copy {
                shard: id.clone(),
                routing: routing.clone(),
                unassigned_nanos: 0,
            };
            // `pathc`: the copy as its relocation cancelled leaves it;
            // `patht`: its relocation's target.
            let keyed = match f[0] {
                "pathc" => copy.cancel_relocation(),
                "patht" => copy.relocation_target().unwrap(),
                _ => copy,
            };
            info.data_paths
                .entry(id)
                .or_default()
                .push((keyed.routing, f[4].into()));
        }
        "reserved" => {
            let (_, id) = shard(f[3], f[4]);
            let space = info
                .reserved
                .entry(f[1].into())
                .or_default()
                .entry(f[2].into())
                .or_default();
            space.total = space.total.saturating_add(num(5));
            space.shards.insert(id);
        }
        other => panic!("info {other}"),
    }
}
