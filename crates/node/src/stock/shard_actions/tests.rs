//! The shard-level handlers over requests Java 3.10.0 wrote (the
//! `oss-stock-wire` recordings) and requests built here, against a stub
//! engine: what reaches the writer and reader, and what the coordinator
//! gets back.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "a test steps through hex digits and shard numbers"
)]

use std::sync::Arc;

use oss_stock_wire::bulk::{
    BulkItemResponse, BulkShardRequest, BulkShardResponse, DocWriteRequest, ResponseKind, Target,
};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handlers, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::stub::{ENGINE_TERM, Stub};
use super::{ACTIONS, Copy, NoShards, Shards, add};
use oss_stock_wire::bulk::actions::{BULK_SHARD_PRIMARY, BULK_SHARD_REPLICA};
use oss_stock_wire::get::actions::GET_SHARD;

const RECORDED: &str = include_str!("../../../../stock-wire/tests/fixtures/bulk-get.txt");

/// A row of the Java recordings, by kind and description.
pub(super) fn recorded(kind: &str, desc: &str) -> Vec<u8> {
    let line = RECORDED
        .lines()
        .find(|l| l.starts_with(&format!("{kind}\t{desc}\t")))
        .unwrap_or_else(|| panic!("{kind} {desc}"));
    let hex = line.rsplit('\t').next().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

pub(super) fn handlers(shards: Arc<dyn Shards>) -> Handlers {
    let mut handlers = Handlers::new();
    add(&mut handlers, shards, super::Member::default());
    handlers
}

/// Sends `body` to `action`'s handler and returns its answer.
pub(super) fn call(
    handlers: &Handlers,
    action: &str,
    body: &[u8],
) -> Result<Vec<u8>, RemoteException> {
    let handler = handlers.get(action).expect("a handler");
    let variable = VariableHeader::default();
    let request = Request {
        action,
        variable: &variable,
        message: body,
        version: WireVersion::SHELL,
    };
    let mut buf = Vec::new();
    handler.handle(&request, &mut Output::new(&mut buf, 1 << 20))?;
    Ok(buf)
}

pub(super) fn encode(
    write: impl FnOnce(&mut Output<'_>) -> Result<(), oss_stock_wire::Error>,
) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

pub(super) fn kind(e: &RemoteException) -> Option<ExceptionKind> {
    e.kind.clone()
}

pub(super) fn message(e: &RemoteException) -> String {
    e.message.clone().unwrap_or_default()
}

pub(super) const SHARD_NOT_FOUND: ExceptionKind = ExceptionKind::OpenSearch(11);
pub(super) const VERSION_CONFLICT: ExceptionKind = ExceptionKind::OpenSearch(52);
pub(super) const RETRY_ON_PRIMARY: ExceptionKind = ExceptionKind::OpenSearch(117);
pub(super) const ILLEGAL_ARGUMENT: ExceptionKind = ExceptionKind::Jdk(6);

/// The recorded primary-phase bulk, and the shard it names.
pub(super) fn recorded_primary() -> (Vec<u8>, ShardId, String, i64) {
    let bytes = recorded("bulk_shard_primary", "alloc=alloc-1;term=3");
    let concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    let Target::Full {
        shard: Some(shard), ..
    } = &concrete.request.header.target
    else {
        panic!("{:?}", concrete.request.header.target);
    };
    (
        bytes.clone(),
        shard.clone(),
        concrete.target_allocation_id.clone(),
        concrete.primary_term,
    )
}

pub(super) fn primary_stub(shard: &ShardId, allocation: &str, term: i64) -> Arc<Stub> {
    Arc::new(Stub::new(
        &shard.index.name,
        &shard.index.uuid,
        shard.id,
        Copy {
            allocation_id: allocation.to_owned(),
            primary: true,
            primary_term: term,
        },
    ))
}

pub(super) fn items_of(bytes: &[u8]) -> Vec<BulkItemResponse> {
    let response = BulkShardResponse::read(&mut Input::new(bytes)).unwrap();
    assert_eq!(
        (response.shard_info.total, response.shard_info.successful),
        (1, 1)
    );
    response.items
}

#[test]
fn a_recorded_primary_bulk_reaches_the_writer_item_for_item() {
    let (bytes, shard, allocation, term) = recorded_primary();
    let concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    let stub = primary_stub(&shard, &allocation, term);
    let handlers = handlers(Arc::clone(&stub) as Arc<dyn Shards>);
    let answer = call(&handlers, BULK_SHARD_PRIMARY, &bytes).expect("answered");
    let items = items_of(&answer);
    let sent: Vec<_> = concrete.request.items.iter().flatten().collect();
    assert_eq!(items.len(), sent.len(), "one answer per item present");
    let bulks = stub.bulks();
    assert_eq!(bulks.len(), 1, "one writer bulk for the shard bulk");
    let bulk = &bulks[0];
    assert_eq!(
        (bulk.index.as_str(), bulk.index_uuid.as_deref(), bulk.shard),
        (
            shard.index.name.as_str(),
            Some(shard.index.uuid.as_str()),
            shard.id
        )
    );
    let mut at = 0;
    for (item, answer) in sent.iter().zip(&items) {
        assert_eq!(answer.id, item.id, "answers keep the request's order");
        match &item.request {
            DocWriteRequest::Update(update) => {
                let failure = answer.failure.as_ref().expect("an update is refused");
                assert_eq!(kind(&failure.cause.exception), Some(ILLEGAL_ARGUMENT));
                assert!(message(&failure.cause.exception).contains("update"));
                assert_eq!(failure.id.as_deref(), Some(update.id.as_str()));
                assert_eq!(answer.op_type, 2);
            }
            DocWriteRequest::Index(index) if index.version_type != 0 => {
                let failure = answer.failure.as_ref().expect("external versions refused");
                assert!(message(&failure.cause.exception).contains("version_type"));
            }
            DocWriteRequest::Index(index) => {
                let op = &bulk.operations[at];
                at += 1;
                assert_eq!(Some(op.id.as_str()), index.id.as_deref());
                assert_eq!(op.source.as_bytes(), index.source.as_slice());
                assert_eq!(op.routing, index.routing);
                assert_eq!(op.require_absent, index.op_type == 1);
                assert_eq!(
                    (op.if_seq_no, op.if_primary_term),
                    (index.if_seq_no, index.if_primary_term)
                );
                if index.if_seq_no == -2 {
                    let response = answer.response.as_ref().expect("applied");
                    assert_eq!(response.kind, ResponseKind::Index);
                    assert_eq!(response.primary_term, ENGINE_TERM, "the writer's term");
                    assert_eq!(
                        (response.shard_info.total, response.shard_info.successful),
                        (1, 1)
                    );
                } else {
                    // The stub holds no document at that sequence number.
                    let failure = answer.failure.as_ref().expect("a lost condition");
                    assert_eq!(kind(&failure.cause.exception), Some(VERSION_CONFLICT));
                }
            }
            DocWriteRequest::Delete(delete) => {
                let op = &bulk.operations[at];
                at += 1;
                assert!(op.deletion);
                assert_eq!(op.id, delete.id);
                let response = answer.response.as_ref().expect("applied");
                assert_eq!(response.kind, ResponseKind::Delete);
                assert_eq!(response.result, 3, "nothing to delete: not_found");
            }
        }
    }
    assert_eq!(at, bulk.operations.len(), "every operation answered");
}

#[test]
fn a_primary_bulk_for_another_copy_or_term_is_refused_as_java_refuses_it() {
    let (bytes, shard, allocation, term) = recorded_primary();
    let cases: [(Arc<dyn Shards>, ExceptionKind, &str); 5] = [
        (
            primary_stub(&shard, "other-alloc", term),
            SHARD_NOT_FOUND,
            "but found [other-alloc]",
        ),
        (
            primary_stub(&shard, &allocation, term + 1),
            SHARD_NOT_FOUND,
            "with term",
        ),
        (
            Arc::new(Stub::new(
                &shard.index.name,
                &shard.index.uuid,
                shard.id,
                Copy {
                    allocation_id: allocation.clone(),
                    primary: false,
                    primary_term: term,
                },
            )),
            RETRY_ON_PRIMARY,
            "not a primary",
        ),
        (
            primary_stub(
                &ShardId {
                    id: shard.id + 1,
                    ..shard.clone()
                },
                &allocation,
                term,
            ),
            SHARD_NOT_FOUND,
            "no such shard",
        ),
        (Arc::new(NoShards), SHARD_NOT_FOUND, "no such shard"),
    ];
    for (shards, expected, words) in cases {
        let refused = call(&handlers(shards), BULK_SHARD_PRIMARY, &bytes).unwrap_err();
        assert_eq!(kind(&refused), Some(expected), "{refused:?}");
        assert!(message(&refused).contains(words), "{refused:?}");
        // Set on the shard asked, as Java sets each.
        let set = refused.root().shard.as_deref().expect("set on its shard");
        assert_eq!(
            (set.index.as_str(), set.uuid.as_str(), set.shard),
            (
                shard.index.name.as_str(),
                shard.index.uuid.as_str(),
                shard.id
            )
        );
    }
}

#[test]
fn a_replica_phase_is_refused_by_name() {
    let bytes = recorded(
        "bulk_shard_replica",
        "alloc=alloc-2;term=3;gcp=10;max_seq_no=12",
    );
    let refused = call(&handlers(Arc::new(NoShards)), BULK_SHARD_REPLICA, &bytes).unwrap_err();
    assert_eq!(kind(&refused), Some(ExceptionKind::Jdk(14)));
    assert!(message(&refused).contains("replica"), "{refused:?}");
}

/// A primary-phase bulk of `items` for the recorded request's shard.
pub(super) fn primary_bulk(items: Vec<DocWriteRequest>) -> (Vec<u8>, Arc<Stub>) {
    let (bytes, shard, allocation, term) = recorded_primary();
    let mut concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    concrete.request.items = items
        .into_iter()
        .enumerate()
        .map(|(i, request)| {
            Some(oss_stock_wire::bulk::BulkItemRequest {
                id: i32::try_from(i).unwrap(),
                request,
                primary_response: None,
            })
        })
        .collect();
    let body = encode(|out| BulkShardRequest::write_concrete(&concrete, out));
    (body, primary_stub(&shard, &allocation, term))
}

/// The recorded bulk's first index item, with `id`, `source` and `op_type`.
pub(super) fn index_item(id: &str, source: &str, op_type: u8) -> DocWriteRequest {
    let (bytes, ..) = recorded_primary();
    let concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    let mut index = concrete
        .request
        .items
        .iter()
        .flatten()
        .find_map(|i| match &i.request {
            DocWriteRequest::Index(index) => Some(index.clone()),
            _ => None,
        })
        .expect("an index item recorded");
    index.id = Some(id.to_owned());
    index.source = source.as_bytes().to_vec();
    index.op_type = op_type;
    index.routing = None;
    index.if_seq_no = -2;
    index.if_primary_term = 0;
    DocWriteRequest::Index(index)
}

#[test]
fn writer_outcomes_become_stock_results_and_failures() {
    let mut external = index_item("ext", "{}", 0);
    if let DocWriteRequest::Index(index) = &mut external {
        index.version = 5;
        index.version_type = 1;
    }
    let mut smile = index_item("smile", "{}", 0);
    if let DocWriteRequest::Index(index) = &mut smile {
        index.content_type = Some("application/smile".to_owned());
    }
    let (body, stub) = primary_bulk(vec![
        index_item("a", r#"{"n":1}"#, 0),
        index_item("a", r#"{"n":2}"#, 0),
        index_item("a", r#"{"n":3}"#, 1),
        index_item("b", r#"{"unparsable":1}"#, 0),
        external,
        smile,
    ]);
    let items = items_of(
        &call(
            &handlers(Arc::clone(&stub) as Arc<dyn Shards>),
            BULK_SHARD_PRIMARY,
            &body,
        )
        .unwrap(),
    );
    let result = |i: usize| items[i].response.as_ref().map(|r| r.result);
    let cause = |i: usize| items[i].failure.as_ref().unwrap().cause.exception.clone();
    assert_eq!(result(0), Some(0), "created");
    assert_eq!(result(1), Some(1), "updated");
    assert_eq!(items[1].response.as_ref().unwrap().version, 2);
    assert_eq!(
        kind(&cause(2)),
        Some(VERSION_CONFLICT),
        "create on an existing id"
    );
    assert_eq!(items[2].op_type, 1);
    assert_eq!(
        kind(&cause(3)),
        Some(ILLEGAL_ARGUMENT),
        "the writer's refusal"
    );
    assert!(message(&cause(3)).contains("unparsable"));
    assert!(
        message(&cause(4)).contains("version_type"),
        "{:?}",
        cause(4)
    );
    assert!(message(&cause(5)).contains("smile"), "{:?}", cause(5));
    assert_eq!(
        stub.bulks()[0].operations.len(),
        4,
        "refused items never reach the writer"
    );
    assert_eq!(stub.source("a").as_deref(), Some(r#"{"n":2}"#));
}

#[test]
fn a_node_holding_no_shard_answers_every_action_as_shard_not_found() {
    let handlers = handlers(Arc::new(NoShards));
    for action in ACTIONS {
        assert!(handlers.contains_key(action), "{action}");
    }
    let (bytes, ..) = recorded_primary();
    assert_eq!(
        kind(&call(&handlers, BULK_SHARD_PRIMARY, &bytes).unwrap_err()),
        Some(SHARD_NOT_FOUND)
    );
    let (_, shard, ..) = recorded_primary();
    let get = encode(|out| super::read_tests::get_shard(&shard, "1").write(out));
    assert_eq!(
        kind(&call(&handlers, GET_SHARD, &get).unwrap_err()),
        Some(SHARD_NOT_FOUND)
    );
}

#[test]
fn a_malformed_request_is_refused_never_a_panic() {
    let handlers = handlers(Arc::new(NoShards));
    let (bytes, ..) = recorded_primary();
    for action in ACTIONS {
        for cut in [0, 1, bytes.len() / 2] {
            let refused = call(&handlers, action, &bytes[..cut]);
            assert!(refused.is_err(), "{action} cut at {cut}");
        }
    }
}

#[test]
fn no_shards_refuses_an_engine_call_naming_the_shard() {
    use oss_transport::actions::read::GetRequest as EngineGet;
    use oss_transport::actions::write::BulkRequest;
    let bulk = NoShards
        .bulk(BulkRequest {
            index: "logs".to_owned(),
            shard: 2,
            ..BulkRequest::default()
        })
        .unwrap_err();
    assert_eq!(kind(&bulk), Some(SHARD_NOT_FOUND));
    // Java's words, the shard set with Java's unknown uuid when the
    // request names none.
    assert_eq!(message(&bulk), "no such shard");
    let set = bulk.shard.as_deref().expect("set on its shard");
    assert_eq!(
        (set.index.as_str(), set.uuid.as_str(), set.shard),
        ("logs", "_na_", 2)
    );
    let get = NoShards
        .get(&EngineGet {
            index: "logs".to_owned(),
            index_uuid: Some("uuid-logs".to_owned()),
            shard: 2,
            ..EngineGet::default()
        })
        .unwrap_err();
    assert_eq!(kind(&get), Some(SHARD_NOT_FOUND));
    assert_eq!(get.shard.map(|s| s.uuid).as_deref(), Some("uuid-logs"));
}
