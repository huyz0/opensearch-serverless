//! An engine for tests of the engines that wrap another: it records each
//! call and answers with values a wrapper cannot make up, and
//! [`assert_forwards`] checks that every call made to a wrapper reaches it.

use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::search_shard::Source;
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{CloseAsk, Copy, SearchAsk, Searched};
use super::engine::{Engine, Lost, Prepared};
use super::plan::Assigned;
use super::support::{INDEX, test_state};

/// What [`Echo::closes_at_once`] answers.
pub(crate) const CLOSES: usize = 5;
/// What [`Echo::opens_at_once`] answers.
pub(crate) const OPENS: usize = 7;

/// An engine that records each call and refuses each request with a
/// message naming it.
#[derive(Default)]
pub(crate) struct Echo {
    calls: Mutex<Vec<&'static str>>,
}

impl Echo {
    fn log(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    /// The calls made so far, taken.
    pub(crate) fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

fn echoed(call: &'static str) -> RemoteException {
    RemoteException {
        message: Some(format!("echo {call}")),
        ..RemoteException::default()
    }
}

impl Engine for Echo {
    fn open(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        self.log("open");
        Err("echo open".to_owned())
    }

    fn prepare(&self, _: &ClusterState, _: &Assigned) -> Prepared {
        self.log("prepare");
        Prepared::Failed("echo prepare".to_owned())
    }

    fn promote(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        self.log("promote");
        Err("echo promote".to_owned())
    }

    fn close(&self, _: &ShardId) {
        self.log("close");
    }

    fn drop_deleted(&self, _: &ShardId) {
        self.log("drop_deleted");
    }

    fn forget_deleted(&self, _: &ClusterState) {
        self.log("forget_deleted");
    }

    fn tidy(&self) {
        self.log("tidy");
    }

    fn lost(&self) -> Vec<Lost> {
        self.log("lost");
        vec![Lost {
            shard: shard(),
            allocation_id: "echo".to_owned(),
            reason: "echo lost".to_owned(),
        }]
    }

    fn closes_at_once(&self) -> usize {
        self.log("closes_at_once");
        CLOSES
    }

    fn opens_at_once(&self) -> usize {
        self.log("opens_at_once");
        OPENS
    }

    fn writes(&self, _: &ShardId) -> Option<bool> {
        self.log("writes");
        Some(true)
    }

    fn bulk(&self, _: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.log("bulk");
        Err(echoed("bulk"))
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.log("get");
        Err(echoed("get"))
    }

    fn search(&self, _: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.log("search");
        Err(echoed("search"))
    }

    fn refresh(&self, _: &ShardId) -> Result<(), RemoteException> {
        self.log("refresh");
        Err(echoed("refresh"))
    }

    fn verify_close(&self, _: &CloseAsk) -> Result<(), RemoteException> {
        self.log("verify_close");
        Err(echoed("verify_close"))
    }

    fn stats(&self, _: &ShardId, _: &CommonStatsFlags) -> Result<CommonStats, RemoteException> {
        self.log("stats");
        Err(echoed("stats"))
    }
}

/// Shard 0 of the test index, its uuid as the test state holds it.
pub(crate) fn shard() -> ShardId {
    let state = state_and_copy().0;
    let uuid = state
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get("index.uuid");
    ShardId {
        index: Index {
            name: INDEX.to_owned(),
            uuid: uuid.unwrap().to_owned(),
        },
        id: 0,
    }
}

/// The test state with a started primary of shard 0 on `member-1`, and
/// that copy.
pub(crate) fn state_and_copy() -> (ClusterState, Assigned) {
    let state = test_state(3, "member-1", &[(0, true, state::STARTED, "a0")]);
    let uuid = state
        .metadata
        .indices
        .get(INDEX)
        .unwrap()
        .settings
        .get("index.uuid");
    let assigned = Assigned {
        shard: ShardId {
            index: Index {
                name: INDEX.to_owned(),
                uuid: uuid.unwrap().to_owned(),
            },
            id: 0,
        },
        copy: Copy {
            allocation_id: "a0".to_owned(),
            primary: true,
            primary_term: 1,
        },
        initializing: false,
        relocation_target: false,
        recovery: "existing store recovery",
        closed: false,
    };
    (state, assigned)
}

fn match_all() -> Source {
    Source {
        query: None,
        from: 0,
        size: 10,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    }
}

fn message<T>(answer: Result<T, RemoteException>) -> String {
    answer.err().and_then(|e| e.message).unwrap_or_default()
}

/// Makes every call of `wrapper` named in `calls` with `state` and
/// `assigned`, and checks that each reached `echo` and that its answer is
/// `echo`'s.
pub(crate) fn assert_forwards(
    wrapper: &dyn Engine,
    echo: &Echo,
    (state, assigned): (&ClusterState, &Assigned),
    calls: &[&'static str],
) {
    let shard = &assigned.shard;
    let source = match_all();
    for &call in calls {
        let answer = match call {
            "open" => wrapper.open(state, assigned).unwrap_err(),
            "prepare" => format!("{:?}", wrapper.prepare(state, assigned)),
            "promote" => wrapper.promote(state, assigned).unwrap_err(),
            "close" => {
                wrapper.close(shard);
                String::new()
            }
            "drop_deleted" => {
                wrapper.drop_deleted(shard);
                String::new()
            }
            "forget_deleted" => {
                wrapper.forget_deleted(state);
                String::new()
            }
            "tidy" => {
                wrapper.tidy();
                String::new()
            }
            "lost" => wrapper
                .lost()
                .into_iter()
                .map(|l| l.reason)
                .collect::<String>(),
            "closes_at_once" => wrapper.closes_at_once().to_string(),
            "opens_at_once" => wrapper.opens_at_once().to_string(),
            "writes" => format!("{:?}", wrapper.writes(shard)),
            "bulk" => message(wrapper.bulk(BulkRequest {
                index: INDEX.into(),
                index_uuid: Some(shard.index.uuid.clone()),
                shard: 0,
                ..BulkRequest::default()
            })),
            "get" => message(wrapper.get(&GetRequest {
                index: INDEX.into(),
                index_uuid: Some(shard.index.uuid.clone()),
                shard: 0,
                id: "1".into(),
                ..GetRequest::default()
            })),
            "search" => message(wrapper.search(&SearchAsk {
                shard,
                source: &source,
                now_millis: 0,
                sort: &[],
            })),
            "refresh" => message(wrapper.refresh(shard)),
            "verify_close" => message(wrapper.verify_close(&CloseAsk {
                shard: shard.clone(),
                block_id: 4,
                block_uuid: None,
                phase1: false,
                closing: true,
                writes: true,
            })),
            "stats" => message(wrapper.stats(shard, &CommonStatsFlags::default())),
            other => panic!("no such call: {other}"),
        };
        let expected = match call {
            "prepare" => format!("{:?}", Prepared::Failed("echo prepare".to_owned())),
            "close" | "drop_deleted" | "forget_deleted" | "tidy" => String::new(),
            "lost" => "echo lost".to_owned(),
            "closes_at_once" => CLOSES.to_string(),
            "opens_at_once" => OPENS.to_string(),
            "writes" => format!("{:?}", Some(true)),
            other => format!("echo {other}"),
        };
        assert_eq!(answer, expected, "{call}: the wrapped engine's answer");
        assert_eq!(echo.take(), [call], "{call} reaches the wrapped engine");
    }
}

/// Every call an engine takes.
pub(crate) const ALL: [&str; 17] = [
    "open",
    "prepare",
    "promote",
    "close",
    "drop_deleted",
    "forget_deleted",
    "tidy",
    "lost",
    "closes_at_once",
    "opens_at_once",
    "writes",
    "bulk",
    "get",
    "search",
    "refresh",
    "verify_close",
    "stats",
];
