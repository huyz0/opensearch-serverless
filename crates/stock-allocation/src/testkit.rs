//! Recorded states for the unit tests: the `before` state of a case in
//! `tests/fixtures/allocation.txt` or `tests/fixtures/deciders.txt`.

use oss_stock_cluster_state::customs::registry;
use oss_stock_cluster_state::{ClusterState, WireCtx};
use oss_transport::version::WireVersion;

use crate::copy::ShardId;

const RECORDED: &str = include_str!("../tests/fixtures/allocation.txt");
const DECIDED: &str = include_str!("../tests/fixtures/deciders.txt");

/// The state before case `name`.
pub(crate) fn before(name: &str) -> ClusterState {
    from(RECORDED, name)
}

/// The state of case `name` in `tests/fixtures/deciders.txt`.
pub(crate) fn decided(name: &str) -> ClusterState {
    from(DECIDED, name)
}

fn from(recorded: &str, name: &str) -> ClusterState {
    let mut lines = recorded
        .lines()
        .skip_while(|l| *l != format!("case {name}"));
    let hex = lines
        .find_map(|l| l.strip_prefix("before "))
        .unwrap_or_else(|| panic!("no case {name}"));
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    let customs = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &customs).unwrap();
    ClusterState::from_bytes(&bytes, &ctx).unwrap()
}

/// Shard `id` of index `name` in `state`.
pub(crate) fn shard(state: &ClusterState, name: &str, id: i32) -> ShardId {
    ShardId::new(&state.routing_table.indices.get(name).unwrap().index, id)
}
