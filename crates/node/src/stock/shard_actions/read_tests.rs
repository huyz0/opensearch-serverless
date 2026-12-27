//! The document reads, get and multi-get, over requests built from the
//! Java recordings, against the stub engine.

use std::sync::Arc;

use oss_stock_wire::common::FetchSource;
use oss_stock_wire::get::actions::{GET_SHARD, MGET_SHARD};
use oss_stock_wire::get::{GetRequest, GetResult, MultiGetShardRequest, MultiGetShardResponse};
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::{DocumentField, GenericValue};
use oss_transport::exception::RemoteException;
use oss_transport::stream::Input;

use super::Shards;
use super::stub::{ENGINE_TERM, Stub};
use super::tests::{
    ILLEGAL_ARGUMENT, SHARD_NOT_FOUND, VERSION_CONFLICT, call, encode, handlers, kind, message,
    primary_stub, recorded, recorded_primary,
};

pub(super) fn get_shard(shard: &ShardId, id: &str) -> GetRequest {
    let mut request =
        GetRequest::read(&mut Input::new(&recorded("get_shard", "id=2;plain"))).unwrap();
    request.header.shard = Some(shard.clone());
    request.id = id.to_owned();
    request
}

fn read_stub() -> (ShardId, Arc<Stub>) {
    let (_, shard, allocation, term) = recorded_primary();
    let stub = primary_stub(&shard, &allocation, term);
    stub.put("1", r#"{"a":1,"b":{"c":2,"d":3}}"#, Some("r1"));
    (shard, stub)
}

fn get(stub: &Arc<Stub>, request: &GetRequest) -> Result<GetResult, RemoteException> {
    let body = encode(|out| request.write(out));
    let answer = call(
        &handlers(Arc::clone(stub) as Arc<dyn Shards>),
        GET_SHARD,
        &body,
    )?;
    Ok(GetResult::read(&mut Input::new(&answer)).unwrap())
}

#[test]
fn a_get_answers_the_document_its_routing_and_the_engine_term() {
    let (shard, stub) = read_stub();
    let found = get(&stub, &get_shard(&shard, "1")).unwrap();
    assert_eq!(
        (found.index.as_str(), found.id.as_str()),
        (shard.index.name.as_str(), "1")
    );
    assert_eq!((found.version, found.primary_term), (1, ENGINE_TERM));
    let doc = found.found.expect("found");
    assert_eq!(doc.source, br#"{"a":1,"b":{"c":2,"d":3}}"#);
    assert_eq!(
        doc.meta_fields,
        vec![DocumentField {
            name: "_routing".to_owned(),
            values: vec![GenericValue::String("r1".to_owned())]
        }]
    );
    let missing = get(&stub, &get_shard(&shard, "nope")).unwrap();
    assert_eq!(
        (missing.found, missing.seq_no, missing.version),
        (None, -2, -1)
    );
    assert_eq!(
        stub.gets()[0].index_uuid.as_deref(),
        Some(shard.index.uuid.as_str())
    );
}

#[test]
fn a_get_filters_the_source_and_checks_the_version_asked() {
    let (shard, stub) = read_stub();
    let mut filtered = get_shard(&shard, "1");
    filtered.fetch_source = Some(FetchSource {
        fetch: true,
        includes: vec!["b".to_owned()],
        excludes: vec!["b.d".to_owned()],
    });
    let doc = get(&stub, &filtered).unwrap().found.unwrap();
    assert_eq!(doc.source, br#"{"b":{"c":2}}"#);
    filtered.fetch_source = Some(FetchSource {
        fetch: false,
        includes: Vec::new(),
        excludes: Vec::new(),
    });
    assert!(
        get(&stub, &filtered)
            .unwrap()
            .found
            .unwrap()
            .source
            .is_empty()
    );
    let mut versioned = get_shard(&shard, "1");
    versioned.version = 9;
    let refused = get(&stub, &versioned).unwrap_err();
    assert_eq!(kind(&refused), Some(VERSION_CONFLICT));
    // Set on its shard, as a Java engine's get sets it.
    let set = refused.root().shard.as_deref().expect("set on its shard");
    assert_eq!(
        (set.index.as_str(), set.shard),
        (shard.index.name.as_str(), shard.id)
    );
    versioned.version = 1;
    assert!(get(&stub, &versioned).unwrap().found.is_some());
    let mut stored = get_shard(&shard, "1");
    stored.stored_fields = Some(vec!["a".to_owned()]);
    assert!(message(&get(&stub, &stored).unwrap_err()).contains("stored_fields"));
    let mut elsewhere = get_shard(&shard, "1");
    elsewhere.header.shard = Some(ShardId {
        id: shard.id.checked_add(1).unwrap(),
        ..shard.clone()
    });
    assert_eq!(
        kind(&get(&stub, &elsewhere).unwrap_err()),
        Some(SHARD_NOT_FOUND)
    );
}

#[test]
fn a_multi_get_answers_each_item_or_its_failure_at_its_location() {
    let (shard, stub) = read_stub();
    let mut request =
        MultiGetShardRequest::read(&mut Input::new(&recorded("mget_shard", "items=3"))).unwrap();
    request.header.shard = Some(shard.clone());
    assert_eq!(request.items.len(), 3);
    request.items[0].1.id = "1".to_owned();
    request.items[0].1.stored_fields = None;
    request.items[0].1.version = -3;
    request.items[0].1.version_type = 0;
    request.items[1].1.id = "nope".to_owned();
    request.items[1].1.stored_fields = None;
    request.items[1].1.version = -3;
    request.items[1].1.version_type = 0;
    request.items[2].1.stored_fields = Some(vec!["x".to_owned()]);
    let body = encode(|out| request.write(out));
    let answer = call(
        &handlers(Arc::clone(&stub) as Arc<dyn Shards>),
        MGET_SHARD,
        &body,
    )
    .unwrap();
    let response = MultiGetShardResponse::read(&mut Input::new(&answer)).unwrap();
    let locations: Vec<_> = response.items.iter().map(|i| i.location).collect();
    let asked: Vec<_> = request.items.iter().map(|(l, _)| *l).collect();
    assert_eq!(locations, asked);
    assert!(response.items[0].response.as_ref().unwrap().found.is_some());
    assert!(response.items[1].response.as_ref().unwrap().found.is_none());
    let failure = response.items[2].failure.as_ref().expect("refused item");
    assert_eq!(failure.id, request.items[2].1.id);
    assert!(message(&failure.cause.exception).contains("stored_fields"));
    assert_eq!(kind(&failure.cause.exception), Some(ILLEGAL_ARGUMENT));
}

#[test]
fn a_multi_get_whose_copy_is_gone_fails_whole_for_another_copy() {
    let (shard, stub) = read_stub();
    stub.fail_gets(super::refuse::not_held(&shard));
    let mut request =
        MultiGetShardRequest::read(&mut Input::new(&recorded("mget_shard", "items=3"))).unwrap();
    request.header.shard = Some(shard.clone());
    for (_, item) in &mut request.items {
        item.stored_fields = None;
        item.version = -3;
        item.version_type = 0;
    }
    let body = encode(|out| request.write(out));
    let refused = call(
        &handlers(Arc::clone(&stub) as Arc<dyn Shards>),
        MGET_SHARD,
        &body,
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(SHARD_NOT_FOUND));
}

#[test]
fn a_version_asked_of_a_missing_document_is_not_found_not_a_conflict() {
    let (shard, stub) = read_stub();
    let mut asked = get_shard(&shard, "nope");
    asked.version = 5;
    let missing = get(&stub, &asked).unwrap();
    assert_eq!((missing.found, missing.version), (None, -1));
}

#[test]
fn stored_fields_decide_the_source_as_stock_does_and_wildcards_are_refused() {
    let (shard, stub) = read_stub();
    let mut none = get_shard(&shard, "1");
    none.stored_fields = Some(Vec::new());
    assert!(get(&stub, &none).unwrap().found.unwrap().source.is_empty());
    let mut source = get_shard(&shard, "1");
    source.stored_fields = Some(vec!["_source".to_owned()]);
    assert!(
        !get(&stub, &source)
            .unwrap()
            .found
            .unwrap()
            .source
            .is_empty()
    );
    let mut wildcard = get_shard(&shard, "1");
    wildcard.fetch_source = Some(FetchSource {
        fetch: true,
        includes: vec!["*.c".to_owned()],
        excludes: Vec::new(),
    });
    let refused = get(&stub, &wildcard).unwrap_err();
    assert!(message(&refused).contains("wildcard"), "{refused:?}");
}
