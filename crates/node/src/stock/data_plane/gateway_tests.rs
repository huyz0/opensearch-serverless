use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use oss_stock_cluster_state::map::Set;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_cluster_state::{ClusterState, SettingValue};
use oss_stock_wire::gateway::{
    BatchRequest, GatewayStartedShard, NodeGatewayStartedShards, NodeGatewayStartedShardsBatch,
    NodeStoreFilesMetadata, NodeStoreFilesMetadataBatch, ShardRequest, actions,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::frame::VariableHeader;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::server::{Handlers, Request};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

use super::super::super::catalog::marker::Storage;
use super::super::super::committed::Committed;
use super::super::super::placement::Placement;
use super::super::engine::Engine;
use super::super::support::{INDEX, Scripted, test_state};

/// The member `id`, as the transport names it.
pub(crate) fn local(id: &str) -> DiscoveryNode {
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    DiscoveryNode {
        name: id.into(),
        id: id.into(),
        ephemeral_id: format!("{id}-ephemeral"),
        host_name: ip.to_string(),
        host_address: ip.to_string(),
        address: TransportAddress {
            ip,
            host: ip.to_string(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// `logs` marked hybrid, its shard 0 routed here as `a0`, in sync as
/// `in_sync` lists.
fn marked(in_sync: &[&str]) -> ClusterState {
    let mut state = test_state(20, "rust-1", &[(0, true, state::STARTED, "a0")]);
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.insert(
        Storage::Hybrid.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    index.in_sync_allocation_ids.insert(
        0,
        Set::from_vec(in_sync.iter().map(|id| (*id).to_owned()).collect()),
    );
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

fn shard(state: &ClusterState, id: i32) -> ShardId {
    let uuid = state
        .routing_table
        .indices
        .get(INDEX)
        .unwrap()
        .index
        .uuid
        .clone();
    ShardId {
        index: Index {
            name: INDEX.to_owned(),
            uuid,
        },
        id,
    }
}

/// The gateway handlers of a hybrid member over `state` and an engine
/// that answers `writes`.
fn handlers(state: Option<ClusterState>, writes: Option<bool>) -> Handlers {
    serving("hybrid", state, writes)
}

/// As [`handlers`], for a member serving `modes`.
fn serving(modes: &str, state: Option<ClusterState>, writes: Option<bool>) -> Handlers {
    let committed = Arc::new(Committed::default());
    if let Some(state) = state {
        committed.applied(Arc::new(state));
    }
    let engine = Scripted::default();
    *engine.writes.lock().unwrap() = writes;
    let engine: Arc<dyn Engine> = Arc::new(engine);
    let mut handlers = Handlers::new();
    let placement = Placement::parse(modes, "").unwrap();
    super::add(
        &mut handlers,
        (&local("rust-1"), &placement),
        &committed,
        &engine,
    );
    handlers
}

fn ask(handlers: &Handlers, action: &str, message: &[u8]) -> Result<Vec<u8>, RemoteException> {
    let variable = VariableHeader::default();
    let request = Request {
        action,
        variable: &variable,
        message,
        version: WireVersion::SHELL,
    };
    let mut buf = Vec::new();
    handlers
        .get(action)
        .unwrap()
        .handle(&request, &mut Output::new(&mut buf, 1 << 20))?;
    Ok(buf)
}

fn batch(shards: &[ShardId]) -> Vec<u8> {
    let request = BatchRequest {
        parent: TaskId::EMPTY,
        shards: shards.iter().map(|s| (s.clone(), String::new())).collect(),
    };
    let mut buf = Vec::new();
    request.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

fn one(shard: &ShardId) -> Vec<u8> {
    let request = ShardRequest {
        parent: TaskId::EMPTY,
        shard: shard.clone(),
        custom_data_path: String::new(),
    };
    let mut buf = Vec::new();
    request.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

/// The started shards batch answer to `shards`, decoded.
fn started(handlers: &Handlers, shards: &[ShardId]) -> NodeGatewayStartedShardsBatch {
    let bytes = ask(handlers, actions::STARTED_SHARDS_BATCH, &batch(shards)).unwrap();
    NodeGatewayStartedShardsBatch::read(&mut Input::new(&bytes)).unwrap()
}

fn holds(id: &str, primary: bool) -> GatewayStartedShard {
    GatewayStartedShard {
        allocation_id: Some(id.to_owned()),
        primary,
        store_exception: None,
        checkpoint: None,
    }
}

#[test]
fn a_member_answers_its_in_sync_copy_primary_where_its_writer_holds_it() {
    let state = marked(&["x9", "a0"]);
    let s0 = shard(&state, 0);
    let answer = started(
        &handlers(Some(state.clone()), Some(true)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(answer.node, local("rust-1"));
    assert_eq!(answer.shards, vec![(s0.clone(), Some(holds("a0", true)))]);
    let answer = started(
        &handlers(Some(state.clone()), Some(false)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(answer.shards, vec![(s0.clone(), Some(holds("a0", false)))]);
    // The copy routed here is out of sync: the bucket holds the in-sync
    // one, so the first in-sync id is answered.
    let state = marked(&["x9", "y8"]);
    let answer = started(
        &handlers(Some(state), Some(false)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(answer.shards, vec![(s0.clone(), Some(holds("x9", false)))]);
    // After a full restart every copy is unassigned: the first in-sync id
    // is answered.
    let mut unassigned = marked(&["x9", "a0"]);
    let mut table =
        std::sync::Arc::unwrap_or_clone(unassigned.routing_table.indices.remove(INDEX).unwrap());
    let mut copies = table.shards.get(&0).unwrap().clone();
    for copy in &mut copies.shards {
        copy.current_node_id = None;
    }
    table.shards.insert(0, copies);
    unassigned
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), table);
    let answer = started(
        &handlers(Some(unassigned), Some(false)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(answer.shards, vec![(s0.clone(), Some(holds("x9", false)))]);
    // The one-shard form answers the same.
    let state = marked(&["x9", "a0"]);
    let bytes = ask(
        &handlers(Some(state), Some(true)),
        actions::STARTED_SHARDS,
        &one(&s0),
    )
    .unwrap();
    let answer = NodeGatewayStartedShards::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(answer.shard, holds("a0", true));
}

#[test]
fn a_member_answers_each_mode_it_serves() {
    let mut state = marked(&["a0"]);
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove(Storage::Hybrid.marker());
    index.settings.0.insert(
        Storage::Ebs.marker().to_owned(),
        SettingValue::String("true".into()),
    );
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let s0 = shard(&state, 0);
    for modes in ["ebs", "hybrid,ebs"] {
        let answer = started(
            &serving(modes, Some(state.clone()), Some(true)),
            std::slice::from_ref(&s0),
        );
        assert_eq!(answer.shards, vec![(s0.clone(), Some(holds("a0", true)))]);
    }
    let answer = started(
        &handlers(Some(state), Some(true)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(
        answer.shards,
        vec![(s0, Some(GatewayStartedShard::default()))]
    );
}

#[test]
fn what_the_member_cannot_open_is_answered_as_held_nowhere() {
    let nothing = Some(GatewayStartedShard::default());
    let state = marked(&["a0"]);
    let s0 = shard(&state, 0);
    // An engine that opens no copy; a member serving ebs only.
    for handlers in [
        handlers(Some(state.clone()), None),
        serving("ebs", Some(state.clone()), Some(true)),
    ] {
        assert_eq!(
            started(&handlers, std::slice::from_ref(&s0)).shards,
            vec![(s0.clone(), nothing.clone())]
        );
    }
    // A shard with no in-sync copy.
    let s7 = shard(&state, 7);
    let answer = started(
        &handlers(Some(state.clone()), Some(true)),
        std::slice::from_ref(&s7),
    );
    assert_eq!(answer.shards, vec![(s7, nothing.clone())]);
    // An index the state does not mark is a stock index.
    let mut stock = state;
    let mut index = std::sync::Arc::unwrap_or_clone(stock.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove(Storage::Hybrid.marker());
    stock
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let answer = started(
        &handlers(Some(stock), Some(true)),
        std::slice::from_ref(&s0),
    );
    assert_eq!(answer.shards, vec![(s0, nothing)]);
}

#[test]
fn each_shard_is_answered_once_and_every_store_listing_is_empty() {
    let state = marked(&["a0"]);
    let (s0, s1) = (shard(&state, 0), shard(&state, 1));
    let handlers = handlers(Some(state), Some(true));
    let asked = [s0.clone(), s1.clone(), s0.clone()];
    let answer = started(&handlers, &asked);
    let answered: Vec<_> = answer.shards.iter().map(|(s, _)| s.clone()).collect();
    assert_eq!(answered, vec![s0.clone(), s1.clone()]);

    let bytes = ask(&handlers, actions::SHARD_STORE_BATCH, &batch(&asked)).unwrap();
    let listing = NodeStoreFilesMetadataBatch::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(listing.node, local("rust-1"));
    let answered: Vec<_> = listing.shards.iter().map(|(s, _)| s.clone()).collect();
    assert_eq!(answered, vec![s0.clone(), s1]);
    for (shard, entry) in &listing.shards {
        let entry = entry.as_ref().unwrap();
        assert_eq!(&entry.store.shard, shard);
        assert!(entry.exception.is_none());
        assert!(entry.store.snapshot.files.is_empty());
        assert!(entry.store.snapshot.commit_user_data.is_empty());
        assert_eq!(entry.store.snapshot.num_docs, 0);
        assert!(entry.store.leases.is_empty());
    }

    let bytes = ask(&handlers, actions::SHARD_STORE, &one(&s0)).unwrap();
    let listing = NodeStoreFilesMetadata::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(listing.store.shard, s0);
    assert!(listing.store.snapshot.files.is_empty());
}

#[test]
fn a_member_whose_state_may_be_behind_refuses_so_it_is_asked_again() {
    let state = marked(&["a0"]);
    let s0 = shard(&state, 0);
    let mut without = state.clone();
    without.metadata.indices.remove(INDEX);
    let mut other = s0.clone();
    other.index.uuid = "another-uuid".to_owned();
    for (state, asked, why) in [
        (None, vec![s0.clone()], "applied no cluster state"),
        (Some(without), vec![s0.clone()], "metadata of [logs]"),
        // One shard the member cannot vouch for refuses the whole batch:
        // the Java's own null for it would be kept, never asked again.
        (
            Some(state.clone()),
            vec![s0.clone(), other],
            "not [another-uuid]",
        ),
    ] {
        let handlers = handlers(state, Some(true));
        let refused = ask(&handlers, actions::STARTED_SHARDS_BATCH, &batch(&asked)).unwrap_err();
        // Never a retryable kind: the manager would wait for the member.
        assert_eq!(refused.kind, Some(ExceptionKind::Jdk(14)), "{refused:?}");
        assert!(
            refused.message.as_deref().unwrap().contains(why),
            "{refused:?}"
        );
        assert!(
            ask(
                &handlers,
                actions::STARTED_SHARDS,
                &one(asked.last().unwrap())
            )
            .is_err()
        );
        // The store listing needs no state.
        assert!(ask(&handlers, actions::SHARD_STORE, &one(&s0)).is_ok());
    }
}

#[test]
fn a_request_that_does_not_decode_is_refused() {
    let handlers = handlers(None, None);
    for action in [
        actions::STARTED_SHARDS,
        actions::STARTED_SHARDS_BATCH,
        actions::SHARD_STORE,
        actions::SHARD_STORE_BATCH,
    ] {
        assert!(ask(&handlers, action, &[0xff, 0xff]).is_err(), "{action}");
    }
}
