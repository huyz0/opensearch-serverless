//! The `close[s]` hop: a stock close's two phases, each read whole and
//! answered as one copy only from a primary held here.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::bulk::{ReplicationHeader, ShardInfo, Target};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output, TaskId};

use super::close::CLOSE_SHARD;
use super::tests::{
    ILLEGAL_ARGUMENT, RETRY_ON_PRIMARY, SHARD_NOT_FOUND, call, handlers, kind, message,
};
use super::{CloseAsk, Copy, SearchAsk, Searched, Shards, refuse};

fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: "orders".to_owned(),
            uuid: "uuid-1".to_owned(),
        },
        id: 1,
    }
}

/// The block `MetadataIndexStateService.createIndexClosingBlock` puts on
/// an index.
fn closing_block() -> ClusterBlock {
    ClusterBlock {
        id: 4,
        uuid: Some("block-uuid".to_owned()),
        description: "index preparing to close. Reopen the index to allow writes again or retry \
                      closing the index to fully close the index."
            .to_owned(),
        levels: vec![1],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".to_owned(),
        allow_release_resources: false,
    }
}

/// A `ShardRequest` as `TransportVerifyShardBeforeCloseAction` writes it,
/// with `extra` after it.
fn request(shard: Option<&ShardId>, phase1: bool, extra: &[u8]) -> Vec<u8> {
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
    closing_block().write(&mut out).unwrap();
    out.bool(phase1).unwrap();
    bytes.extend_from_slice(extra);
    bytes
}

/// Holds one copy of [`shard`], and records each close asked of it.
struct Holds {
    copy: Option<Copy>,
    asked: Mutex<Vec<CloseAsk>>,
    refuse: bool,
}

impl Holds {
    fn new(primary: Option<bool>, refuse: bool) -> Arc<Self> {
        Arc::new(Self {
            copy: primary.map(|primary| Copy {
                allocation_id: "alloc".to_owned(),
                primary,
                primary_term: 1,
            }),
            asked: Mutex::default(),
            refuse,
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
        if self.refuse {
            return Err(refuse::illegal_state("a write raced the check".to_owned()));
        }
        Ok(())
    }
}

#[test]
fn both_phases_reach_the_engine_with_the_closes_block_and_answer_one_copy() {
    let holds = Holds::new(Some(true), false);
    let handlers = handlers(holds.clone());
    for phase1 in [true, false] {
        let answer = call(
            &handlers,
            CLOSE_SHARD,
            &request(Some(&shard()), phase1, &[]),
        )
        .unwrap();
        let mut input = Input::new(&answer);
        let info = ShardInfo::read(&mut input).unwrap();
        input.finish("a replication response").unwrap();
        assert_eq!((info.total, info.successful), (1, 1));
        assert!(info.failures.is_empty());
    }
    let asked = holds.asked.lock().unwrap().clone();
    let expect = |phase1| CloseAsk {
        shard: shard(),
        block_id: 4,
        block_uuid: Some("block-uuid".to_owned()),
        phase1,
        closing: true,
        writes: true,
    };
    assert_eq!(asked, vec![expect(true), expect(false)]);
}

#[test]
fn a_close_reaching_no_primary_held_here_is_not_asked_of_the_engine() {
    for (primary, wanted) in [(None, SHARD_NOT_FOUND), (Some(false), RETRY_ON_PRIMARY)] {
        let holds = Holds::new(primary, false);
        let refused = call(
            &handlers(holds.clone()),
            CLOSE_SHARD,
            &request(Some(&shard()), false, &[]),
        )
        .unwrap_err();
        assert_eq!(kind(&refused), Some(wanted), "{primary:?}: {refused:?}");
        assert!(holds.asked.lock().unwrap().is_empty());
    }
}

#[test]
fn an_engine_refusing_the_close_fails_it_and_the_default_refuses_by_name() {
    let refused = call(
        &handlers(Holds::new(Some(true), true)),
        CLOSE_SHARD,
        &request(Some(&shard()), false, &[]),
    )
    .unwrap_err();
    assert!(message(&refused).contains("raced"), "{refused:?}");

    /// Holds the shard as primary but serves no close.
    struct Unserved(Arc<Holds>);
    impl Shards for Unserved {
        fn copy(&self, s: &ShardId) -> Option<Copy> {
            self.0.copy(s)
        }
        fn bulk(&self, r: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
            self.0.bulk(r)
        }
        fn get(&self, r: &GetRequest) -> Result<GetResponse, RemoteException> {
            self.0.get(r)
        }
        fn search(&self, a: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
            self.0.search(a)
        }
    }
    let unserved = Unserved(Holds::new(Some(true), false));
    let refused = call(
        &handlers(Arc::new(unserved)),
        CLOSE_SHARD,
        &request(Some(&shard()), true, &[]),
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(ILLEGAL_ARGUMENT), "{refused:?}");
    assert!(
        message(&refused).contains("close of [orders][1]"),
        "{refused:?}"
    );
}

#[test]
fn a_close_with_bytes_past_its_end_or_naming_no_shard_is_refused_unread() {
    let holds = Holds::new(Some(true), false);
    let handlers = handlers(holds.clone());
    assert!(
        call(
            &handlers,
            CLOSE_SHARD,
            &request(Some(&shard()), false, &[0])
        )
        .is_err()
    );
    let refused = call(&handlers, CLOSE_SHARD, &request(None, false, &[])).unwrap_err();
    assert!(message(&refused).contains("names no shard"), "{refused:?}");
    assert!(holds.asked.lock().unwrap().is_empty());
}

#[test]
fn a_close_runs_on_its_own_lane_never_on_the_shared_workers() {
    let lanes = super::lanes(true);
    let serving: Vec<_> = lanes
        .iter()
        .filter(|lane| lane.actions.iter().any(|a| a == CLOSE_SHARD))
        .collect();
    assert_eq!(serving.len(), 1);
    assert_eq!(
        serving[0].actions,
        vec![CLOSE_SHARD.to_owned(), super::block::BLOCK_SHARD.to_owned()]
    );
    assert_eq!(serving[0].workers, super::CLOSE_WORKERS);
}
