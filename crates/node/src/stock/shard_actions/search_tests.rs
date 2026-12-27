//! The search phases over the requests Java 3.10.0 wrote (the
//! `oss-stock-wire` search recordings) and requests built from them,
//! against the stub engine.

use std::sync::Arc;

use oss_stock_wire::search::actions::{CAN_MATCH, FETCH_ID, FREE_CONTEXT, QUERY};
use oss_stock_wire::search::{
    CanMatchResponse, ContextId, FetchSearchResult, FreeContextRequest, FreeContextResponse,
    QueryFetchSearchResult, QueryResult, QuerySearchResult, SearchSource, ShardFetchSearchRequest,
    ShardSearchRequest, TopHits,
};
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::search_shard::hit_options::{Sort, SortOrder};
use oss_transport::actions::search_shard::{HitOptions, Query};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::Handlers;
use oss_transport::stream::Input;

use super::stub::Stub;
use super::tests::{ILLEGAL_ARGUMENT, SHARD_NOT_FOUND, call, encode, handlers, kind, message};
use super::{Copy, NoShards, Shards};

const RECORDED: &str = include_str!("../../../../stock-wire/tests/fixtures/search.txt");

pub(super) const ILLEGAL_STATE: ExceptionKind = ExceptionKind::Jdk(14);
const REJECTED: ExceptionKind = ExceptionKind::Jdk(18);

/// A row of the Java search recordings, by name.
pub(super) fn recorded(name: &str) -> Vec<u8> {
    let line = RECORDED
        .lines()
        .find(|l| l.starts_with(&format!("{name}\t")))
        .unwrap_or_else(|| panic!("{name}"));
    let hex = line.rsplit('\t').next().unwrap();
    hex.as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
        .collect()
}

pub(super) fn request(name: &str) -> ShardSearchRequest {
    ShardSearchRequest::read(&mut Input::new(&recorded(name))).unwrap()
}

pub(super) fn bytes_of(request: &ShardSearchRequest) -> Vec<u8> {
    encode(|out| request.write(out))
}

/// A stub holding the recordings' shard (`logs`/`uuid-1`/2) with `docs`
/// documents, `doc-0` first.
fn stub_with(shard: &ShardId, docs: usize) -> Arc<Stub> {
    let stub = Arc::new(Stub::new(
        &shard.index.name,
        &shard.index.uuid,
        shard.id,
        Copy {
            allocation_id: "alloc-1".to_owned(),
            primary: false,
            primary_term: 1,
        },
    ));
    for at in 0..docs {
        stub.put(&format!("doc-{at}"), &format!("{{\"n\":{at}}}"), None);
    }
    stub
}

pub(super) fn setup(docs: usize) -> (Arc<Stub>, Handlers, ShardSearchRequest) {
    let asked = request("query_request_basic");
    let stub = stub_with(&asked.shard, docs);
    let handlers = handlers(Arc::clone(&stub) as Arc<dyn Shards>);
    (stub, handlers, asked)
}

pub(super) fn query(
    handlers: &Handlers,
    asked: &ShardSearchRequest,
) -> Result<QueryResult, RemoteException> {
    let answer = call(handlers, QUERY, &bytes_of(asked))?;
    match QuerySearchResult::read(&mut Input::new(&answer)).unwrap() {
        QuerySearchResult::Result(result) => Ok(*result),
        QuerySearchResult::Null => panic!("a null result"),
    }
}

/// The recorded fetch request, naming `context` and `docs`.
fn fetch_bytes(context: &ContextId, docs: &[i32]) -> Vec<u8> {
    let mut fetch =
        ShardFetchSearchRequest::read(&mut Input::new(&recorded("fetch_request"))).unwrap();
    fetch.fetch.context = context.clone();
    fetch.fetch.doc_ids = docs.to_vec();
    encode(|out| fetch.write(out))
}

pub(super) fn fetch(
    handlers: &Handlers,
    context: &ContextId,
    docs: &[i32],
) -> Result<FetchSearchResult, RemoteException> {
    let answer = call(handlers, FETCH_ID, &fetch_bytes(context, docs))?;
    Ok(FetchSearchResult::read(&mut Input::new(&answer)).unwrap())
}

pub(super) fn free(handlers: &Handlers, context: &ContextId) -> bool {
    let mut asked =
        FreeContextRequest::read(&mut Input::new(&recorded("free_context_request"))).unwrap();
    asked.context = context.clone();
    let answer = call(handlers, FREE_CONTEXT, &encode(|out| asked.write(out))).unwrap();
    FreeContextResponse::read(&mut Input::new(&answer))
        .unwrap()
        .freed
}

pub(super) fn ids(hits: &oss_stock_wire::search::SearchHits) -> Vec<String> {
    hits.hits.iter().map(|h| h.id.clone().unwrap()).collect()
}

#[test]
fn a_recorded_query_phase_reaches_the_reader_and_answers_a_top_by_position() {
    let (stub, handlers, asked) = setup(3);
    let result = query(&handlers, &asked).expect("answered");
    let searches = stub.searches();
    assert_eq!(searches.len(), 1);
    let (source, now) = &searches[0];
    assert_eq!(*now, 1_735_000_000_000, "the coordinator's now");
    assert_eq!((source.from, source.size), (0, 10), "the whole window");
    let expected = asked.source.as_ref().unwrap().source();
    assert_eq!(source.query, expected.query, "the query as sent");
    assert_eq!(source.fetch_source, expected.fetch_source);
    assert_eq!((result.from, result.size), (0, 10));
    assert_eq!(result.top_docs.total.value, 3);
    assert!(!result.top_docs.total.lower_bound);
    assert_eq!(result.top_docs.max_score.to_bits(), 2.0f32.to_bits());
    let TopHits::Scores(docs) = &result.top_docs.hits else {
        panic!("{:?}", result.top_docs.hits);
    };
    let named: Vec<(i32, f32)> = docs.iter().map(|d| (d.doc, d.score)).collect();
    assert_eq!(named, vec![(0, 2.0), (1, 1.875), (2, 1.75)]);
    assert_eq!(result.service_time_ewma, -1);
    assert_eq!(result.request.as_ref(), Some(&asked), "the request echoed");
}

#[test]
fn a_fetch_reads_the_positions_asked_in_order_then_frees_the_context() {
    let (_stub, handlers, asked) = setup(3);
    let context = query(&handlers, &asked).unwrap().context;
    let fetched = fetch(&handlers, &context, &[2, 0]).expect("fetched");
    assert_eq!(fetched.context, context);
    assert_eq!(ids(&fetched.hits), vec!["doc-2", "doc-0"]);
    assert_eq!(fetched.hits.hits[0].source, b"{\"n\":2}");
    assert_eq!(fetched.hits.hits[0].score.to_bits(), 1.75f32.to_bits());
    assert_eq!(fetched.hits.hits[1].score.to_bits(), 2.0f32.to_bits());
    assert_eq!(fetched.hits.total.unwrap().value, 3);
    assert_eq!(
        (fetched.hits.hits[0].version, fetched.hits.hits[0].seq_no),
        (-1, -2),
        "no version or seq_no unless asked, and asking is refused"
    );
    let again = fetch(&handlers, &context, &[0]).expect_err("freed");
    assert_eq!(kind(&again), Some(ILLEGAL_STATE));
    assert_eq!(
        message(&again),
        format!("No search context found for id [{}]", context.id)
    );
    assert!(!free(&handlers, &context), "nothing left to free");
}

#[test]
fn a_fetch_of_a_doc_outside_the_top_is_refused_and_frees_the_context() {
    let (_stub, handlers, asked) = setup(2);
    let context = query(&handlers, &asked).unwrap().context;
    for doc in [2, -1] {
        let context = if doc == 2 {
            context.clone()
        } else {
            query(&handlers, &asked).unwrap().context
        };
        let e = fetch(&handlers, &context, &[0, doc]).expect_err("refused");
        assert_eq!(kind(&e), Some(ILLEGAL_STATE));
        assert!(message(&e).contains(&format!("doc id [{doc}]")), "{e:?}");
        assert!(!free(&handlers, &context));
    }
}

#[test]
fn a_freed_context_is_gone_and_another_session_names_nothing() {
    let (_stub, handlers, asked) = setup(2);
    let context = query(&handlers, &asked).unwrap().context;
    let other = ContextId {
        session: "session-a".to_owned(),
        id: context.id,
    };
    assert!(!free(&handlers, &other), "another node's session");
    assert!(free(&handlers, &context));
    assert!(!free(&handlers, &context));
    assert_eq!(
        kind(&fetch(&handlers, &context, &[0]).unwrap_err()),
        Some(ILLEGAL_STATE)
    );
}

#[test]
fn a_shard_with_no_hits_keeps_no_context() {
    let (_stub, handlers, asked) = setup(0);
    let result = query(&handlers, &asked).unwrap();
    assert_eq!(result.top_docs.total.value, 0);
    assert!(result.top_docs.max_score.is_nan());
    assert!(!free(&handlers, &result.context), "nothing was kept");
}

#[test]
fn a_search_of_one_shard_answers_query_and_fetch_at_once() {
    let (_stub, handlers, mut asked) = setup(4);
    asked.number_of_shards = 1;
    let mut source = asked.source.clone().unwrap();
    let mut inner = source.source().clone();
    inner.query = None;
    inner.from = 1;
    inner.size = 2;
    source = SearchSource::new(&inner, &HitOptions::default()).unwrap();
    asked.source = Some(source);
    let answer = call(&handlers, QUERY, &bytes_of(&asked)).expect("answered");
    let both = QueryFetchSearchResult::read(&mut Input::new(&answer)).unwrap();
    let QuerySearchResult::Result(result) = &both.query else {
        panic!("null");
    };
    assert_eq!((result.from, result.size), (1, 2));
    assert_eq!(result.request.as_ref(), Some(&asked), "the request echoed");
    let TopHits::Scores(docs) = &result.top_docs.hits else {
        panic!();
    };
    assert_eq!(docs.len(), 3, "the top of the whole window");
    assert_eq!(ids(&both.fetch.hits), vec!["doc-1", "doc-2"], "after from");
    assert!(!free(&handlers, &both.fetch.context), "nothing was kept");
}

#[test]
fn the_request_is_echoed_in_the_result_as_a_java_shard_echoes_it() {
    // A Java coordinator stamps its network times on the request it reads
    // back, and fails the shard with a null pointer when there is none.
    let (_stub, handlers, asked) = setup(4);
    let result = query(&handlers, &asked).expect("answered");
    assert_eq!(result.request, Some(asked));
    // Every query answer a Java shard sent in the recorded run carries it.
    let set = super::broadcast_tests::live();
    let mut answers = 0;
    for frame in set.frames(QUERY, oss_testkit::stock_fixtures::Kind::Response) {
        let bytes = super::broadcast_tests::message(&set, frame);
        // A source this port does not read (another aggregation) is
        // passed over.
        let Ok(QuerySearchResult::Result(java)) = QuerySearchResult::read(&mut Input::new(&bytes))
        else {
            continue;
        };
        assert!(java.request.is_some(), "{}", frame.file);
        answers += 1;
    }
    assert!(answers > 0, "no recorded query answer");
}

#[test]
fn an_alias_filter_is_joined_to_the_query() {
    let (stub, handlers, _) = setup(1);
    let mut asked = request("query_request_full");
    asked.scroll = None;
    asked.reader_id = None;
    asked.keep_alive = None;
    asked.index_boost = 1.0;
    let filter = asked
        .alias_filter
        .filter
        .clone()
        .expect("recorded with one");
    query(&handlers, &asked).expect("answered");
    let (source, _) = stub.searches().pop().unwrap();
    let Query::Bool {
        must, filter: f, ..
    } = &source.query.unwrap().query
    else {
        panic!("not a bool");
    };
    assert_eq!(must.len(), 1);
    assert_eq!(must[0].query, Query::MatchAll, "no query is match-all");
    assert_eq!(f.as_slice(), std::slice::from_ref(filter.query()));
}

#[test]
fn what_the_engines_do_not_serve_is_refused_by_name_before_the_reader() {
    let (stub, handlers, basic) = setup(1);
    let mut boosted = basic.clone();
    boosted.index_boost = 2.0;
    let mut ascending = basic.clone();
    let mut source = ascending.source.clone().unwrap().source().clone();
    source.query = None;
    let options = HitOptions {
        sort: Some(vec![Sort::Score(SortOrder::Asc)]),
        ..HitOptions::default()
    };
    ascending.source = Some(SearchSource::new(&source, &options).unwrap());
    let cases = [
        (request("query_request_full"), "a scroll search"),
        (request("query_request_sort"), "sorting by a field"),
        (request("query_request_hit_options"), "sorting by a field"),
        (boosted, "an index boost"),
        (ascending, "sorting by a field or ascending score"),
    ];
    for (asked, named) in cases {
        let e = query(&handlers, &asked).expect_err(named);
        assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT), "{named}");
        assert!(message(&e).starts_with(named), "{named}: {e:?}");
        assert!(message(&e).ends_with("is not served yet"), "{e:?}");
    }
    // Each hit option of the recorded request refused in turn.
    let shaped = request("query_request_hit_options");
    let source = shaped.source.as_ref().unwrap();
    let mut options = source.options().clone();
    options.sort = None;
    let mut peeled = Vec::new();
    for named in ["highlighting", "docvalue_fields", "stored_fields"] {
        let mut asked = shaped.clone();
        asked.source = Some(SearchSource::new(source.source(), &options).unwrap());
        let e = query(&handlers, &asked).expect_err(named);
        assert!(message(&e).starts_with(named), "{named}: {e:?}");
        match named {
            "highlighting" => options.highlight = None,
            "docvalue_fields" => options.docvalue_fields = None,
            _ => options.stored_fields = None,
        }
        peeled.push(named);
    }
    assert_eq!(peeled.len(), 3);
    assert!(stub.searches().is_empty(), "the reader was never asked");
    // A source the stock reader refuses is refused with its reason.
    let e = call(
        &handlers,
        QUERY,
        &recorded("query_request_highlight_options"),
    )
    .unwrap_err();
    assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT));
    assert!(message(&e).contains("highlight options"), "{e:?}");
}

#[test]
fn the_default_score_order_is_served_as_no_sort() {
    let (stub, handlers, mut asked) = setup(1);
    let mut source = asked.source.clone().unwrap().source().clone();
    source.query = None;
    let options = HitOptions {
        sort: Some(vec![Sort::Score(SortOrder::Desc)]),
        ..HitOptions::default()
    };
    asked.source = Some(SearchSource::new(&source, &options).unwrap());
    query(&handlers, &asked).expect("served");
    assert_eq!(stub.searches().len(), 1);
}

#[test]
fn a_source_left_out_is_match_all_for_the_first_ten() {
    let (stub, handlers, mut asked) = setup(1);
    asked.source = None;
    let result = query(&handlers, &asked).unwrap();
    assert_eq!((result.from, result.size), (0, 10));
    let (source, _) = stub.searches().pop().unwrap();
    assert_eq!((source.query, source.from, source.size), (None, 0, 10));
}

#[test]
fn contexts_past_their_bound_are_refused_as_a_rejection() {
    let (stub, handlers, asked) = setup(1);
    stub.result_bytes(65 << 20);
    let e = query(&handlers, &asked).expect_err("past 64 MiB");
    assert_eq!(kind(&e), Some(REJECTED));
    assert!(
        message(&e).contains("too many open search contexts"),
        "{e:?}"
    );
}

#[test]
fn a_shard_not_held_is_not_found_in_every_phase_that_names_one() {
    let handlers = handlers(Arc::new(NoShards));
    let e = query(&handlers, &request("query_request_basic")).unwrap_err();
    assert_eq!(kind(&e), Some(SHARD_NOT_FOUND));
    // Java's words, and the shard set on it, which the coordinator's REST
    // answer shows as `index` and `shard`.
    assert_eq!(message(&e), "no such shard");
    let set = e.shard.as_deref().expect("set on its shard");
    assert_eq!((set.index.as_str(), set.shard), ("logs", 2));
    let e = call(&handlers, CAN_MATCH, &recorded("can_match_request")).unwrap_err();
    assert_eq!(kind(&e), Some(SHARD_NOT_FOUND));
    assert!(e.shard.is_some(), "{e:?}");
}

#[test]
fn can_match_says_a_held_shard_may_match() {
    let (stub, handlers, _) = setup(0);
    let answer = call(&handlers, CAN_MATCH, &recorded("can_match_request")).unwrap();
    let response = CanMatchResponse::read(&mut Input::new(&answer)).unwrap();
    assert!(response.can_match);
    assert!(response.min_max.is_none());
    assert!(stub.searches().is_empty(), "can_match searches nothing");
}

#[test]
fn bytes_that_are_not_a_request_are_refused() {
    let (_stub, handlers, _) = setup(0);
    for action in [QUERY, FETCH_ID, CAN_MATCH, FREE_CONTEXT] {
        let e = call(&handlers, action, &[0xff]).expect_err(action);
        assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT), "{action}");
    }
}
