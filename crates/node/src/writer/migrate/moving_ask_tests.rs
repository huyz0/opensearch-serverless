//! The seal asked where a shard is held: which nodes it asks, and the
//! holder's refusals.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey};
use oss_transport::actions::slot_seal::{SealRequest, SealResponse};
use oss_transport::actions::tail::ShardRef;
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, Purpose};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};

use super::SealHandler;
use crate::writer::{OpenRefused, Routes, WriterRole};

struct Lease;
impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}
impl ShardAdmission for Lease {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

/// Routes that place every shard on `owner`, know `logs` (two shards),
/// answer `down` as a store outage, and answer seals asked of other nodes
/// from `answers`, recording whom they asked.
#[derive(Default)]
struct Stub {
    owner: Option<String>,
    answers: Mutex<VecDeque<Result<(), OpenRefused>>>,
    asked: Mutex<Vec<String>>,
}

impl Routes for Stub {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "logs").then(info)
    }
    fn resolve(&self, name: &str, _: Purpose) -> Result<Option<IndexInfo>, oss_rest::Exception> {
        if name == "down" {
            return Err(oss_writer::bulk::lookup_unavailable(name, "store down"));
        }
        Ok(self.index(name))
    }
    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        self.owner.clone().map_or(Owner::Local, Owner::Node)
    }
    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
    fn seal_remote(
        &self,
        node: &str,
        _: &IndexInfo,
        _: u32,
        _: bool,
        wait: Duration,
    ) -> Result<(), OpenRefused> {
        assert!(
            !wait.is_zero() && wait <= Duration::from_secs(30),
            "{wait:?}"
        );
        self.asked.lock().unwrap().push(node.to_owned());
        self.answers.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }
}

fn info() -> IndexInfo {
    IndexInfo {
        name: "logs".to_owned(),
        uuid: "logs-uuid".to_owned(),
        shards: 2,
        layout: None,
        partition_size: 1,
        routing_shards: 2,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::of_settings(b"{}"),
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

fn role(stub: &Arc<Stub>) -> Arc<WriterRole> {
    let blobs = Arc::new(Emulator::new(1 << 24, 4)) as Arc<dyn BlobStore>;
    let log = NodeLogStore::new(blobs, "", "seal").expect("log");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        1,
        Box::new(Lease),
        Box::new(Lease),
        CommitterConfig {
            window: Duration::ZERO,
            ..Default::default()
        },
    ));
    Arc::new(WriterRole::new(
        committer,
        Arc::clone(stub) as Arc<dyn Routes>,
    ))
}

fn held_by(node: &str) -> Result<(), OpenRefused> {
    Err(OpenRefused {
        reason: format!("held by [{node}]"),
        holder: Some(node.to_owned()),
    })
}

fn ask(index: &str, uuid: &str, shard: i32) -> SealRequest {
    SealRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: index.to_owned(),
            index_uuid: uuid.to_owned(),
            shard,
        },
        sealed: true,
    }
}

fn refusal(answer: SealResponse) -> String {
    match answer {
        SealResponse::Refused { reason, holder } => {
            assert_eq!(holder, None);
            reason
        }
        SealResponse::Done => panic!("sealed"),
    }
}

#[test]
fn the_holder_refuses_what_it_cannot_seal_here() {
    let stub = Arc::new(Stub::default());
    let handler = SealHandler::new(role(&stub));
    let cases = [
        (ask("logs", "logs-uuid", -1), "a negative shard"),
        (
            ask("logs", "other-uuid", 0),
            "no index [logs] of uuid [other-uuid]",
        ),
        (ask("gone", "x", 0), "no index [gone]"),
        (ask("down", "x", 0), "the catalog did not answer for [down]"),
        (ask("logs", "logs-uuid", 2), "[logs] has no shard 2"),
        (ask("logs", "logs-uuid", 0), "this node holds no shard"),
    ];
    for (request, expected) in cases {
        let reason = refusal(handler.answer(&request));
        assert!(reason.contains(expected), "{reason} lacks {expected}");
    }
    assert!(stub.asked.lock().unwrap().is_empty(), "the holder asks on");
}

#[test]
fn the_handler_reads_the_ask_and_writes_the_answer() {
    let stub = Arc::new(Stub::default());
    let handler = SealHandler::new(role(&stub));
    let variable = VariableHeader::default();
    let bad = Request {
        action: oss_transport::actions::slot_seal::SEAL_ACTION,
        variable: &variable,
        message: &[1, 2],
        version: WireVersion::SHELL,
    };
    let mut buf = Vec::new();
    assert!(
        handler
            .handle(&bad, &mut Output::new(&mut buf, 1 << 16))
            .is_err()
    );
    let mut message = Vec::new();
    ask("logs", "logs-uuid", -1)
        .write(&mut Output::new(&mut message, 1 << 16))
        .unwrap();
    let good = Request {
        message: &message,
        ..bad
    };
    let mut out = Vec::new();
    handler
        .handle(&good, &mut Output::new(&mut out, 1 << 16))
        .expect("answers");
    let answer = SealResponse::read(&mut Input::new(&out)).unwrap();
    assert!(refusal(answer).contains("negative"));
}

#[cfg(all(feature = "reader", feature = "coordinator"))]
mod where_held {
    use std::time::Instant;

    use super::*;

    fn stub(owner: Option<&str>, answers: Vec<Result<(), OpenRefused>>) -> Arc<Stub> {
        Arc::new(Stub {
            owner: owner.map(str::to_owned),
            answers: Mutex::new(answers.into()),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn later() -> Instant {
        Instant::now().checked_add(Duration::from_secs(60)).unwrap()
    }

    #[test]
    fn a_seal_placed_elsewhere_asks_the_owner_then_the_holder_it_names() {
        let stub = stub(Some("nb"), vec![held_by("nc"), Ok(())]);
        let role = role(&stub);
        role.seal_where_held(&info(), 0, true, later())
            .expect("sealed at nc");
        assert_eq!(*stub.asked.lock().unwrap(), ["nb", "nc"]);
        // The holder is remembered, so the next seal asks it first.
        role.seal_where_held(&info(), 0, true, later())
            .expect("sealed at nc");
        assert_eq!(*stub.asked.lock().unwrap(), ["nb", "nc", "nc"]);
    }

    #[test]
    fn a_seal_asks_two_nodes_at_most() {
        let stub = stub(Some("nb"), vec![held_by("nc"), held_by("nd")]);
        let why = role(&stub)
            .seal_where_held(&info(), 0, true, later())
            .unwrap_err();
        assert!(why.contains("[nd]"), "{why}");
        assert_eq!(*stub.asked.lock().unwrap(), ["nb", "nc"]);
    }

    #[test]
    fn a_refusal_naming_no_holder_fails_and_forgets_the_holder() {
        let refused = Err(OpenRefused::from("nb is down".to_owned()));
        let stub = stub(Some("nb"), vec![held_by("nc"), refused, Ok(())]);
        let role = role(&stub);
        let why = role.seal_where_held(&info(), 0, true, later()).unwrap_err();
        assert_eq!(why, "nb is down");
        // nc was forgotten: the next seal asks placement's nb again.
        role.seal_where_held(&info(), 0, true, later())
            .expect("sealed");
        assert_eq!(*stub.asked.lock().unwrap(), ["nb", "nc", "nb"]);
    }

    #[test]
    fn a_seal_past_its_deadline_asks_no_one() {
        let stub = stub(Some("nb"), Vec::new());
        let why = role(&stub)
            .seal_where_held(&info(), 0, true, Instant::now())
            .unwrap_err();
        assert!(why.contains("time ran out"), "{why}");
        assert!(stub.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn a_seal_placed_here_runs_here() {
        let stub = stub(None, Vec::new());
        let why = role(&stub)
            .seal_where_held(&info(), 0, true, later())
            .unwrap_err();
        assert!(why.contains("this node holds no shard"), "{why}");
        assert!(stub.asked.lock().unwrap().is_empty());
    }
}
