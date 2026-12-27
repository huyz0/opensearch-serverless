//! The bulk answer's edges: deletes, refresh policies, retryable and
//! aborted items, coordinator retries of generated ids, version
//! conditions, and a writer answering short.

use std::sync::Arc;

use oss_stock_wire::bulk::actions::BULK_SHARD_PRIMARY;
use oss_stock_wire::bulk::{BulkItemRequest, BulkShardRequest, DocWriteRequest, RefreshPolicy};
use oss_transport::exception::ExceptionKind;
use oss_transport::stream::Input;

use super::Shards;
use super::stub::Stub;
use super::tests::{
    ILLEGAL_ARGUMENT, call, encode, handlers, index_item, items_of, kind, message, primary_stub,
    recorded_primary,
};

/// A primary-phase bulk of `items` under `refresh`, and a stub holding the
/// copy it is for.
fn bulk(items: Vec<BulkItemRequest>, refresh: RefreshPolicy) -> (Vec<u8>, Arc<Stub>) {
    let (bytes, shard, allocation, term) = recorded_primary();
    let mut concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    concrete.request.items = items.into_iter().map(Some).collect();
    concrete.request.refresh = refresh;
    let body = encode(|out| BulkShardRequest::write_concrete(&concrete, out));
    (body, primary_stub(&shard, &allocation, term))
}

fn item(id: i32, request: DocWriteRequest) -> BulkItemRequest {
    BulkItemRequest {
        id,
        request,
        primary_response: None,
    }
}

/// The recorded bulk's delete item, for `id`.
fn delete_item(id: &str) -> DocWriteRequest {
    let (bytes, ..) = recorded_primary();
    let concrete = BulkShardRequest::read_primary(&mut Input::new(&bytes)).unwrap();
    let mut delete = concrete
        .request
        .items
        .iter()
        .flatten()
        .find_map(|i| match &i.request {
            DocWriteRequest::Delete(delete) => Some(delete.clone()),
            _ => None,
        })
        .expect("a delete recorded");
    delete.id = id.to_owned();
    delete.routing = None;
    delete.if_seq_no = -2;
    delete.if_primary_term = 0;
    DocWriteRequest::Delete(delete)
}

fn send(stub: &Arc<Stub>, body: &[u8]) -> Vec<oss_stock_wire::bulk::BulkItemResponse> {
    let answer = call(
        &handlers(Arc::clone(stub) as Arc<dyn Shards>),
        BULK_SHARD_PRIMARY,
        body,
    )
    .expect("answered");
    items_of(&answer)
}

#[test]
fn a_delete_of_a_document_answers_deleted_and_refresh_true_is_forced() {
    let (body, stub) = bulk(vec![item(0, delete_item("gone"))], RefreshPolicy::Immediate);
    stub.put("gone", "{}", None);
    let items = send(&stub, &body);
    let response = items[0].response.as_ref().expect("applied");
    assert_eq!(response.result, 2, "deleted");
    assert!(response.forced_refresh, "refresh=true forces a refresh");
    assert!(stub.bulks()[0].refresh);
    assert_eq!(stub.source("gone"), None);
}

#[test]
fn wait_for_refreshes_without_forcing() {
    let (body, stub) = bulk(
        vec![item(0, index_item("a", "{}", 0))],
        RefreshPolicy::WaitUntil,
    );
    let items = send(&stub, &body);
    assert!(!items[0].response.as_ref().unwrap().forced_refresh);
    assert!(stub.bulks()[0].refresh, "the writer waits for visibility");
    let (body, stub) = bulk(vec![item(0, index_item("a", "{}", 0))], RefreshPolicy::None);
    send(&stub, &body);
    assert!(!stub.bulks()[0].refresh);
}

#[test]
fn a_retryable_writer_refusal_is_a_rejection() {
    let (body, stub) = bulk(
        vec![item(0, index_item("a", r#"{"busy":1}"#, 0))],
        RefreshPolicy::None,
    );
    let items = send(&stub, &body);
    let cause = &items[0].failure.as_ref().unwrap().cause.exception;
    assert_eq!(kind(cause), Some(ExceptionKind::Jdk(18)), "429");
    assert_eq!(cause.http_status(), 429);
}

// docs/specs/stock-ebs AC-18
#[test]
fn a_writer_unavailable_for_its_zones_fails_the_item_as_unavailable_shards() {
    let (body, stub) = bulk(
        vec![item(0, index_item("a", r#"{"down":1}"#, 0))],
        RefreshPolicy::None,
    );
    let (_, shard, _, _) = recorded_primary();
    let items = send(&stub, &body);
    let cause = &items[0].failure.as_ref().unwrap().cause.exception;
    // `UnavailableShardsException`: a Java coordinator reads the item's
    // status from the class, a 503.
    assert_eq!(kind(cause), Some(ExceptionKind::OpenSearch(131)));
    // Java's words name the shard in front (`buildMessage`); the
    // cluster's own mark is not the client's to read.
    assert_eq!(
        message(cause),
        format!(
            "[{}][{}] fewer than 3 zones hold quorum log replicas",
            shard.index.name, shard.id
        )
    );
}

#[test]
fn an_item_a_previous_primary_aborted_is_answered_again_not_written() {
    let (first, stub) = bulk(
        vec![item(0, index_item("a", r#"{"busy":1}"#, 0))],
        RefreshPolicy::None,
    );
    let mut aborted = send(&stub, &first).remove(0);
    aborted.failure.as_mut().unwrap().aborted = true;
    let (body, stub) = bulk(
        vec![
            BulkItemRequest {
                id: 0,
                request: index_item("a", "{}", 0),
                primary_response: Some(aborted.clone()),
            },
            item(1, index_item("b", "{}", 0)),
        ],
        RefreshPolicy::None,
    );
    let items = send(&stub, &body);
    assert_eq!(items[0], aborted);
    assert_eq!(stub.bulks()[0].operations.len(), 1);
    assert_eq!(stub.bulks()[0].operations[0].id, "b");
}

#[test]
fn a_retried_create_of_a_generated_id_overwrites_a_client_id_create_conflicts() {
    let mut retried = index_item("gen", r#"{"n":2}"#, 1);
    if let DocWriteRequest::Index(index) = &mut retried {
        index.is_retry = true;
        index.auto_generated_timestamp = 1_700_000_000_000;
    }
    let (body, stub) = bulk(
        vec![item(0, retried), item(1, index_item("mine", "{}", 1))],
        RefreshPolicy::None,
    );
    stub.put("gen", r#"{"n":1}"#, None);
    stub.put("mine", "{}", None);
    let items = send(&stub, &body);
    assert!(items[0].response.is_some(), "{:?}", items[0]);
    assert_eq!(stub.source("gen").as_deref(), Some(r#"{"n":2}"#));
    assert!(!stub.bulks()[0].operations[0].require_absent);
    assert!(stub.bulks()[0].operations[1].require_absent);
    assert!(
        items[1].failure.is_some(),
        "an id the client chose stays a create"
    );
}

#[test]
fn match_deleted_is_served_only_as_a_create() {
    let with_version = |op_type: u8| {
        let mut request = index_item("v", "{}", op_type);
        if let DocWriteRequest::Index(index) = &mut request {
            index.version = -4;
        }
        request
    };
    let (body, stub) = bulk(
        vec![item(0, with_version(1)), item(1, with_version(0))],
        RefreshPolicy::None,
    );
    let items = send(&stub, &body);
    assert!(items[0].response.is_some(), "a create carries it");
    let cause = &items[1].failure.as_ref().unwrap().cause.exception;
    assert_eq!(kind(cause), Some(ILLEGAL_ARGUMENT));
    assert!(message(cause).contains("version [-4]"), "{cause:?}");
}

#[test]
fn a_writer_answering_short_fails_the_request_never_mismatches_items() {
    let (body, stub) = bulk(
        vec![
            item(0, index_item("a", "{}", 0)),
            item(1, index_item("b", "{}", 0)),
        ],
        RefreshPolicy::None,
    );
    stub.answer_short();
    let refused = call(
        &handlers(Arc::clone(&stub) as Arc<dyn Shards>),
        BULK_SHARD_PRIMARY,
        &body,
    )
    .unwrap_err();
    assert_eq!(kind(&refused), Some(ExceptionKind::Jdk(14)));
    assert!(
        message(&refused).contains("1 outcomes for 2"),
        "{refused:?}"
    );
}
