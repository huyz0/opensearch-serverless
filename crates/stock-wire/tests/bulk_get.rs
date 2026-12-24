//! The bulk, get and multi-get codecs, generic values and doc value
//! formats against what stock 3.10.0's own classes wrote
//! (`tests/fixtures/bulk-get.txt`, recorded by `BulkGetRecordings.java`).

// ARITH: indexes into fixture rows; an overflow panics the test in a debug
// build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use oss_stock_wire::bulk::{
    BulkItemRequest, BulkShardRequest, BulkShardResponse, Concrete, DeleteRequest, DocWriteRequest,
    RefreshPolicy, ReplicationHeader, ResponseKind, Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::get::{
    GetRequest, GetResult, MultiGetShardRequest, MultiGetShardResponse, SingleShardHeader,
};
use oss_stock_wire::shard::{Index, ShardId};
use oss_stock_wire::{DocValueFormat, Error, GenericValue};
use oss_transport::exception::ExceptionKind;
use oss_transport::stream::{Input, Output, TaskId};

struct Row {
    kind: String,
    desc: String,
    bytes: Vec<u8>,
}

fn rows() -> Vec<Row> {
    include_str!("fixtures/bulk-get.txt")
        .lines()
        .map(|line| {
            let mut cols = line.split('\t');
            let kind = cols.next().unwrap().to_owned();
            let desc = cols.next().unwrap().to_owned();
            let hex = cols.next().unwrap();
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect();
            Row { kind, desc, bytes }
        })
        .collect()
}

/// Decodes a row as its kind says, and re-encodes it.
fn round_trip(kind: &str, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut input = Input::new(bytes);
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 1 << 20);
    match kind {
        "generic" => GenericValue::read(&mut input)?.write(&mut out)?,
        "format" => DocValueFormat::read(&mut input)?.write(&mut out)?,
        "bulk_shard" => BulkShardRequest::read(&mut input)?.write(&mut out)?,
        "bulk_shard_primary" => {
            BulkShardRequest::write_concrete(
                &BulkShardRequest::read_primary(&mut input)?,
                &mut out,
            )?;
        }
        "bulk_shard_replica" => {
            BulkShardRequest::write_concrete(
                &BulkShardRequest::read_replica(&mut input)?,
                &mut out,
            )?;
        }
        "bulk_shard_response" => BulkShardResponse::read(&mut input)?.write(&mut out)?,
        "get_shard" => GetRequest::read(&mut input)?.write(&mut out)?,
        "get_response" => GetResult::read(&mut input)?.write(&mut out)?,
        "mget_shard" => MultiGetShardRequest::read(&mut input)?.write(&mut out)?,
        "mget_shard_response" => MultiGetShardResponse::read(&mut input)?.write(&mut out)?,
        other => panic!("unknown row kind {other}"),
    }
    if input.remaining() != 0 {
        return Err(Error::malformed("a row", "bytes left over"));
    }
    Ok(buf)
}

#[test]
fn every_recording_decodes_and_re_encodes_to_the_same_bytes() {
    let rows = rows();
    assert!(rows.len() >= 50, "{}", rows.len());
    for row in &rows {
        let again = round_trip(&row.kind, &row.bytes)
            .unwrap_or_else(|e| panic!("{} {}: {e}", row.kind, row.desc));
        assert_eq!(again, row.bytes, "{} {}", row.kind, row.desc);
    }
    for kind in [
        "generic",
        "format",
        "bulk_shard",
        "bulk_shard_primary",
        "bulk_shard_replica",
        "bulk_shard_response",
        "get_shard",
        "get_response",
        "mget_shard",
        "mget_shard_response",
    ] {
        assert!(rows.iter().any(|r| r.kind == kind), "{kind}");
    }
}

fn row(kind: &str, desc: &str) -> Vec<u8> {
    rows()
        .into_iter()
        .find(|r| r.kind == kind && r.desc == desc)
        .unwrap_or_else(|| panic!("{kind} {desc}"))
        .bytes
}

#[test]
fn a_shard_bulk_carries_the_fields_java_wrote() {
    let bytes = row("bulk_shard", "items=7;refresh=wait_until;parent=node-1:7");
    let bulk = BulkShardRequest::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(bulk.header.parent.task, Some(("node-1".to_owned(), 7)));
    assert_eq!(bulk.refresh, RefreshPolicy::WaitUntil);
    assert_eq!(bulk.header.wait_for_active_shards, 2);
    assert_eq!(
        bulk.header.timeout,
        TimeValue {
            duration: 30,
            unit: 3
        }
    );
    assert_eq!(bulk.header.routed_version, 42);
    let Target::Full {
        shard: Some(shard),
        index,
    } = &bulk.header.target
    else {
        panic!("{:?}", bulk.header.target)
    };
    assert_eq!(
        (
            shard.index.name.as_str(),
            shard.index.uuid.as_str(),
            shard.id
        ),
        ("logs", "uuid-logs", 2)
    );
    assert_eq!(index, "logs");
    assert_eq!(bulk.items.len(), 7);
    let items: Vec<_> = bulk.items.iter().map(|i| i.as_ref().unwrap()).collect();
    assert_eq!(
        items.iter().map(|i| i.id).collect::<Vec<_>>(),
        [0, 2, 4, 6, 8, 10, 12]
    );
    let DocWriteRequest::Index(index) = &items[0].request else {
        panic!()
    };
    assert_eq!(index.id.as_deref(), Some("1"));
    assert_eq!(index.routing.as_deref(), Some("r1"));
    assert_eq!(index.pipeline.as_deref(), Some("pipe"));
    assert_eq!(
        (index.op_type, index.if_seq_no, index.if_primary_term),
        (1, 4, 2)
    );
    assert_eq!(
        index.content_type.as_deref(),
        Some("application/json; charset=UTF-8")
    );
    assert_eq!(
        index.header.target,
        Target::Thin {
            index: Some("logs".to_owned())
        }
    );
    let DocWriteRequest::Delete(delete) = &items[2].request else {
        panic!()
    };
    assert_eq!(
        (delete.id.as_str(), delete.routing.as_deref()),
        ("3", Some("r3"))
    );
    let DocWriteRequest::Update(doc) = &items[3].request else {
        panic!()
    };
    assert_eq!(doc.retry_on_conflict, 3);
    assert!(doc.doc.is_some() && doc.upsert.is_some() && doc.script.is_none());
    assert_eq!(doc.fetch_source.as_ref().unwrap().includes, ["n"]);
    let DocWriteRequest::Update(script) = &items[4].request else {
        panic!()
    };
    let script_body = script.script.as_ref().unwrap();
    assert_eq!(
        (script_body.script_type, script_body.lang.as_deref()),
        (0, Some("painless"))
    );
    assert!(script.scripted_upsert);
    let DocWriteRequest::Update(stored) = &items[5].request else {
        panic!()
    };
    assert_eq!(stored.script.as_ref().unwrap().script_type, 1);
    let DocWriteRequest::Index(external) = &items[6].request else {
        panic!()
    };
    assert_eq!((external.version, external.version_type), (9, 1));
}

#[test]
fn the_primary_and_replica_phases_carry_their_terms_and_checkpoints() {
    let primary = BulkShardRequest::read_primary(&mut Input::new(&row(
        "bulk_shard_primary",
        "alloc=alloc-1;term=3",
    )))
    .unwrap();
    assert_eq!(
        (primary.target_allocation_id.as_str(), primary.primary_term),
        ("alloc-1", 3)
    );
    assert!(primary.replica.is_none());
    let replica = BulkShardRequest::read_replica(&mut Input::new(&row(
        "bulk_shard_replica",
        "alloc=alloc-2;term=3;gcp=10;max_seq_no=12",
    )))
    .unwrap();
    let checkpoints = replica.replica.unwrap();
    assert_eq!(
        (
            checkpoints.global_checkpoint,
            checkpoints.max_seq_no_of_updates_or_deletes
        ),
        (10, 12)
    );
    let first = replica.request.items[0].as_ref().unwrap();
    let response = first
        .primary_response
        .as_ref()
        .unwrap()
        .response
        .as_ref()
        .unwrap();
    assert_eq!((response.seq_no, response.shard_info.total), (10, 2));
}

#[test]
fn a_shard_response_carries_results_and_failures() {
    let bytes = row("bulk_shard_response", "items=7;ewma=1234567;queue=3");
    let response = BulkShardResponse::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(
        (response.service_time_ewma_nanos, response.node_queue_size),
        (1_234_567, 3)
    );
    assert_eq!(response.items.len(), 7);
    let created = response.items[0].response.as_ref().unwrap();
    assert_eq!(
        (created.kind, created.result, created.forced_refresh),
        (ResponseKind::Index, 0, true)
    );
    let deleted = response.items[1].response.as_ref().unwrap();
    assert_eq!((deleted.kind, deleted.result), (ResponseKind::Delete, 3));
    assert_eq!(
        deleted.shard_info.failures[0].node.as_deref(),
        Some("node-9")
    );
    assert_eq!(
        deleted.shard_info.failures[0].status,
        "INTERNAL_SERVER_ERROR"
    );
    assert_eq!(response.items[2].response.as_ref().unwrap().result, 4);
    let updated = response.items[3].response.as_ref().unwrap();
    assert_eq!(
        updated.get.as_ref().unwrap().found.as_ref().unwrap().source,
        br#"{"n":2}"#
    );
    let conflict = response.items[4].failure.as_ref().unwrap();
    assert_eq!(
        conflict.cause.exception.kind,
        Some(ExceptionKind::OpenSearch(52))
    );
    assert_eq!(
        response.items[5]
            .failure
            .as_ref()
            .unwrap()
            .cause
            .exception
            .kind,
        Some(ExceptionKind::OpenSearch(29))
    );
    let mapping = &response.items[6].failure.as_ref().unwrap().cause.exception;
    assert_eq!(mapping.kind, Some(ExceptionKind::OpenSearch(126)));
    assert_eq!(
        mapping.cause.as_ref().unwrap().kind,
        Some(ExceptionKind::Jdk(6))
    );
}

#[test]
fn gets_carry_the_fields_java_wrote() {
    let get = GetRequest::read(&mut Input::new(&row(
        "get_shard",
        "id=1;routing=r1;stored=a,b",
    )))
    .unwrap();
    assert_eq!(
        get.stored_fields.as_deref(),
        Some(&["a".to_owned(), "b".to_owned()][..])
    );
    assert_eq!(
        (get.preference.as_deref(), get.refresh, get.realtime),
        (Some("_local"), true, false)
    );
    assert_eq!((get.version, get.version_type), (5, 2));
    assert_eq!(get.header.shard.as_ref().unwrap().id, 2);
    let found = GetResult::read(&mut Input::new(&row(
        "get_response",
        "found;fields=1;meta=1",
    )))
    .unwrap();
    let doc = found.found.unwrap();
    assert_eq!(doc.fields[0].name, "tags");
    assert_eq!(
        doc.meta_fields[0].values,
        [GenericValue::String("r1".to_owned())]
    );
    let missing = GetResult::read(&mut Input::new(&row("get_response", "not_found"))).unwrap();
    assert!(missing.found.is_none());
    let mget = MultiGetShardRequest::read(&mut Input::new(&row("mget_shard", "items=3"))).unwrap();
    assert_eq!(
        mget.items.iter().map(|(l, _)| *l).collect::<Vec<_>>(),
        [0, 3, 5]
    );
    assert!(!mget.items[2].1.fetch_source.as_ref().unwrap().fetch);
    let answer = MultiGetShardResponse::read(&mut Input::new(&row(
        "mget_shard_response",
        "items=3;failure=1",
    )))
    .unwrap();
    assert!(answer.items[1].failure.is_some() && answer.items[1].response.is_none());
}

#[test]
fn a_get_built_in_rust_writes_what_java_wrote() {
    let get = GetRequest {
        header: SingleShardHeader {
            parent: TaskId::EMPTY,
            shard: None,
            index: Some("logs".to_owned()),
        },
        id: "2".to_owned(),
        routing: None,
        preference: None,
        refresh: false,
        stored_fields: None,
        realtime: true,
        version_type: 0,
        version: -3,
        fetch_source: None,
    };
    let mut buf = Vec::new();
    get.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
    assert_eq!(buf, row("get_shard", "id=2;plain"));
    let mut buf = Vec::new();
    GenericValue::Map {
        ordered: true,
        entries: vec![
            ("z".to_owned(), GenericValue::Int(1)),
            (
                "a".to_owned(),
                GenericValue::List(vec![GenericValue::Int(2), GenericValue::Int(3)]),
            ),
        ],
    }
    .write(&mut Output::new(&mut buf, 1 << 10))
    .unwrap();
    assert_eq!(buf, row("generic", "linked_map"));
    let mut buf = Vec::new();
    DocValueFormat::Decimal("#.##".to_owned())
        .write(&mut Output::new(&mut buf, 64))
        .unwrap();
    assert_eq!(buf, row("format", "decimal"));
}

#[test]
fn no_prefix_or_byte_change_of_a_recording_panics() {
    for row in rows() {
        for end in 0..row.bytes.len() {
            assert!(
                round_trip(&row.kind, &row.bytes[..end]).is_err(),
                "{} {} at {end}",
                row.kind,
                row.desc
            );
        }
        for at in 0..row.bytes.len().min(64) {
            for flip in [0x01u8, 0x80, 0xff] {
                let mut bytes = row.bytes.clone();
                bytes[at] ^= flip;
                let _ = round_trip(&row.kind, &bytes);
            }
        }
    }
}

fn default_header(target: Target) -> ReplicationHeader {
    ReplicationHeader {
        parent: TaskId::EMPTY,
        target,
        wait_for_active_shards: -2,
        // TimeValue.timeValueMinutes(1).
        timeout: TimeValue {
            duration: 1,
            unit: 4,
        },
        routed_version: 0,
    }
}

fn shard() -> ShardId {
    ShardId {
        index: Index {
            name: "logs".to_owned(),
            uuid: "uuid-logs".to_owned(),
        },
        id: 2,
    }
}

#[test]
fn a_bulk_and_its_primary_phase_built_in_rust_write_what_java_wrote() {
    let bulk = BulkShardRequest {
        header: default_header(Target::Full {
            shard: Some(shard()),
            index: "logs".to_owned(),
        }),
        refresh: RefreshPolicy::None,
        items: vec![
            None,
            Some(BulkItemRequest {
                id: 1,
                request: DocWriteRequest::Delete(DeleteRequest {
                    header: default_header(Target::Thin {
                        index: Some("other".to_owned()),
                    }),
                    refresh: RefreshPolicy::None,
                    id: "x".to_owned(),
                    routing: None,
                    version: -3,
                    version_type: 0,
                    if_seq_no: -2,
                    if_primary_term: 0,
                }),
                primary_response: None,
            }),
        ],
    };
    let mut buf = Vec::new();
    bulk.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
    assert_eq!(buf, row("bulk_shard", "items=2;null_item;other_index"));
    // The primary phase wraps a request; its own fields are built here.
    let recorded = row("bulk_shard_primary", "alloc=alloc-1;term=3");
    let inner = BulkShardRequest::read_primary(&mut Input::new(&recorded))
        .unwrap()
        .request;
    let primary = Concrete {
        target_allocation_id: "alloc-1".to_owned(),
        primary_term: 3,
        replica: None,
        request: inner,
    };
    let mut buf = Vec::new();
    BulkShardRequest::write_concrete(&primary, &mut Output::new(&mut buf, 1 << 12)).unwrap();
    assert_eq!(buf, recorded);
}

#[test]
fn a_missing_document_built_in_rust_writes_what_java_wrote() {
    let missing = GetResult {
        index: "logs".to_owned(),
        id: "9".to_owned(),
        seq_no: -2,
        primary_term: 0,
        version: -1,
        found: None,
    };
    let mut buf = Vec::new();
    missing.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
    assert_eq!(buf, row("get_response", "not_found"));
}
