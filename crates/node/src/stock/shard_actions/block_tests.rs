//! The `block/add[s]` hop: an index block's verify, read whole and asked
//! of the engine as a verify pass only from a primary held here.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::bulk::{ReplicationHeader, ShardInfo, Target};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output, TaskId};

use super::super::tests::{RETRY_ON_PRIMARY, SHARD_NOT_FOUND, call, handlers, kind, message};
use super::super::{CloseAsk, Copy, SearchAsk, Searched, Shards, refuse};
use super::BLOCK_SHARD;

fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: "orders".to_owned(),
            uuid: "uuid-1".to_owned(),
        },
        id: 1,
    }
}

/// The block `MetadataIndexStateService.createUUIDBasedBlock` makes of
/// `APIBlock.WRITE` while it verifies.
fn write_block() -> ClusterBlock {
    ClusterBlock {
        id: 8,
        uuid: Some("block-uuid".to_owned()),
        description: "moving to block index write (api)".to_owned(),
        levels: vec![1],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".to_owned(),
        allow_release_resources: false,
    }
}

/// A `ShardRequest` as `TransportVerifyShardIndexBlockAction` writes it,
/// with `extra` after it.
fn request(shard: Option<&ShardId>, extra: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut out = Output::new(&mut bytes, 1 << 20);
    ReplicationHeader {
        parent: TaskId::EMPTY,
        target: Target::Full {
            shard: shard.cloned(),
            index: "orders".to_owned(),
        },
        wait_for_active_shards: 0,
        timeout: TimeValue::millis(60_000),
        routed_version: 7,
    }
    .write(&mut out)
    .unwrap();
    write_block().write(&mut out).unwrap();
    bytes.extend_from_slice(extra);
    bytes
}

/// Holds one copy of [`shard`], and records each verify asked of it.
struct Holds {
    copy: Option<Copy>,
    asked: Mutex<Vec<CloseAsk>>,
}

impl Holds {
    fn new(primary: Option<bool>) -> Arc<Self> {
        Arc::new(Self {
            copy: primary.map(|primary| Copy {
                allocation_id: "alloc".to_owned(),
                primary,
                primary_term: 1,
            }),
            asked: Mutex::default(),
        })
    }
}

impl Shards for Holds {
    fn copy(&self, asked: &ShardId) -> Option<Copy> {
        (asked == &shard()).then(|| self.copy.clone()).flatten()
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        Err(refuse::not_held_named(
            &request.index,
            request.index_uuid.as_deref(),
            request.shard,
        ))
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(refuse::not_held_named(
            &request.index,
            request.index_uuid.as_deref(),
            request.shard,
        ))
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        Err(refuse::not_held(ask.shard))
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        self.asked.lock().unwrap().push(ask.clone());
        Ok(())
    }
}

#[test]
fn a_block_verify_reaches_the_engine_as_a_verify_pass_and_answers_one_copy() {
    let holds = Holds::new(Some(true));
    let answer = call(
        &handlers(holds.clone()),
        BLOCK_SHARD,
        &request(Some(&shard()), &[]),
    )
    .unwrap();
    let mut input = Input::new(&answer);
    let info = ShardInfo::read(&mut input).unwrap();
    input.finish("a replication response").unwrap();
    assert_eq!((info.total, info.successful), (1, 1));
    assert_eq!(
        holds.asked.lock().unwrap().clone(),
        vec![CloseAsk {
            shard: shard(),
            block_id: 8,
            block_uuid: Some("block-uuid".to_owned()),
            phase1: false,
            closing: false,
            writes: true,
        }]
    );
}

#[test]
fn a_block_verify_reaching_no_primary_held_here_is_not_asked_of_the_engine() {
    for (primary, wanted) in [(None, SHARD_NOT_FOUND), (Some(false), RETRY_ON_PRIMARY)] {
        let holds = Holds::new(primary);
        let refused = call(
            &handlers(holds.clone()),
            BLOCK_SHARD,
            &request(Some(&shard()), &[]),
        )
        .unwrap_err();
        assert_eq!(kind(&refused), Some(wanted), "{primary:?}: {refused:?}");
        assert!(holds.asked.lock().unwrap().is_empty());
    }
}

#[test]
fn a_block_verify_with_bytes_past_its_end_or_naming_no_shard_is_refused_unread() {
    let holds = Holds::new(Some(true));
    let handlers = handlers(holds.clone());
    assert!(call(&handlers, BLOCK_SHARD, &request(Some(&shard()), &[0])).is_err());
    let refused = call(&handlers, BLOCK_SHARD, &request(None, &[])).unwrap_err();
    assert!(message(&refused).contains("names no shard"), "{refused:?}");
    assert!(holds.asked.lock().unwrap().is_empty());
}

#[test]
fn a_block_verify_runs_on_the_close_lane() {
    let lanes = super::super::lanes(true);
    let serving: Vec<_> = lanes
        .iter()
        .filter(|lane| lane.actions.iter().any(|a| a == BLOCK_SHARD))
        .collect();
    assert_eq!(serving.len(), 1);
    assert_eq!(serving[0].workers, super::super::CLOSE_WORKERS);
}
