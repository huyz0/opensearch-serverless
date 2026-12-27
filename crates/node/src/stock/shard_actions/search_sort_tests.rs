//! Searches sorted by fields over the requests Java 3.10.0 wrote, against
//! the stub engine: the sort reaches the engine, and the top is answered as
//! `TopFieldDocs` with the keys' formats.

use oss_stock_wire::DocValueFormat;
use oss_stock_wire::search::actions::QUERY;
use oss_stock_wire::search::{
    QueryFetchSearchResult, QuerySearchResult, SearchSource, SortValue, TopHits,
};
use oss_transport::actions::search_shard::HitOptions;
use oss_transport::actions::search_shard::hit_options::{Sort, SortOrder};
use oss_transport::stream::Input;

use super::search_tests::{ILLEGAL_STATE, bytes_of, fetch, ids, query, request, setup};
use super::tests::{call, kind, message};
use super::{Sorted, Top};

#[test]
fn a_recorded_field_sort_reaches_the_engine_and_answers_field_docs() {
    let (stub, handlers, mut asked) = setup(3);
    let sorted = request("query_request_sort");
    asked.source = sorted.source.clone();
    let result = query(&handlers, &asked).expect("served");
    let asked_sort = sorted
        .source
        .as_ref()
        .unwrap()
        .options()
        .sort
        .clone()
        .unwrap();
    assert_eq!(stub.sorts(), vec![asked_sort.clone()]);
    let TopHits::Fields { fields, docs } = &result.top_docs.hits else {
        panic!("not field docs: {:?}", result.top_docs.hits);
    };
    assert_eq!(fields.len(), asked_sort.len());
    assert_eq!(docs.len(), 3);
    assert_eq!(docs[2].fields, vec![SortValue::Long(2)]);
    assert!(docs.iter().all(|d| d.doc.score.is_nan()), "no scores");
    assert!(result.top_docs.max_score.is_nan());
    assert_eq!(result.sort_value_formats, Some(vec![DocValueFormat::Raw]));
    // The fetch reads the hits by position, as by score.
    let fetched = fetch(&handlers, &result.context, &[2, 0]).expect("fetched");
    assert_eq!(ids(&fetched.hits), vec!["doc-2", "doc-0"]);
}

#[test]
fn an_ascending_score_and_the_recorded_hit_options_sort_are_sorts() {
    let (stub, handlers, asked) = setup(2);
    let mut source = asked.source.clone().unwrap().source().clone();
    source.query = None;
    let ascending = HitOptions {
        sort: Some(vec![Sort::Score(SortOrder::Asc)]),
        ..HitOptions::default()
    };
    let mut by_score = asked.clone();
    by_score.source = Some(SearchSource::new(&source, &ascending).unwrap());
    let result = query(&handlers, &by_score).expect("served");
    assert!(matches!(result.top_docs.hits, TopHits::Fields { .. }));
    // The hit options' own sort, its other parts taken away.
    let shaped = request("query_request_hit_options");
    let options = HitOptions {
        sort: shaped.source.as_ref().unwrap().options().sort.clone(),
        ..HitOptions::default()
    };
    let mut keyed = asked.clone();
    keyed.source = Some(SearchSource::new(&source, &options).unwrap());
    query(&handlers, &keyed).expect("served");
    assert_eq!(stub.sorts().len(), 2);
    assert_eq!(stub.sorts()[1], options.sort.unwrap());
}

#[test]
fn a_sorted_search_of_one_shard_answers_its_field_docs_with_the_fetch() {
    let (_stub, handlers, mut asked) = setup(3);
    asked.number_of_shards = 1;
    asked.source = request("query_request_sort").source;
    let answer = call(&handlers, QUERY, &bytes_of(&asked)).expect("answered");
    let both = QueryFetchSearchResult::read(&mut Input::new(&answer)).unwrap();
    let QuerySearchResult::Result(result) = &both.query else {
        panic!("null");
    };
    assert!(matches!(result.top_docs.hits, TopHits::Fields { .. }));
    assert!(result.sort_value_formats.is_some());
    assert_eq!(ids(&both.fetch.hits), vec!["doc-0", "doc-1", "doc-2"]);
    assert!(both.fetch.hits.hits.iter().all(|h| h.score.is_nan()));
}

#[test]
fn an_empty_shard_still_answers_field_docs() {
    let (_stub, handlers, mut asked) = setup(0);
    asked.source = request("query_request_sort").source;
    let result = query(&handlers, &asked).expect("served");
    let TopHits::Fields { fields, docs } = &result.top_docs.hits else {
        panic!("not field docs");
    };
    assert_eq!((fields.len(), docs.len()), (1, 0));
}

fn sorted_top(values: usize, keys: usize) -> Top {
    Top {
        total: 9,
        exact: true,
        max_score: None,
        scores: vec![f32::NAN; 2],
        timed_out: false,
        terminated_early: None,
        aggregations: Vec::new(),
        sorted: Some(Sorted {
            fields: Vec::new(),
            formats: vec![DocValueFormat::Raw; keys],
            values: vec![vec![SortValue::Long(1)]; values],
        }),
    }
}

#[test]
fn a_top_in_another_order_than_asked_fails_the_shard() {
    let (stub, handlers, mut asked) = setup(2);
    // Sorted keys for a search by score.
    stub.answer_top(sorted_top(2, 1));
    let e = query(&handlers, &asked).expect_err("by score");
    assert_eq!(kind(&e), Some(ILLEGAL_STATE));
    assert!(message(&e).contains("another order"), "{e:?}");
    // A hit without its values, or keys that are not the sort's.
    asked.source = request("query_request_sort").source;
    for top in [sorted_top(1, 1), sorted_top(2, 3)] {
        stub.answer_top(top);
        let e = query(&handlers, &asked).expect_err("sorted wrong");
        assert!(message(&e).contains("not the sort's"), "{e:?}");
    }
    // No keys at all for a sorted search.
    let mut plain = sorted_top(0, 0);
    plain.sorted = None;
    plain.scores = vec![1.0];
    plain.max_score = Some(1.0);
    stub.answer_top(plain);
    let e = query(&handlers, &asked).expect_err("unsorted");
    assert!(message(&e).contains("another order"), "{e:?}");
}

#[test]
fn a_sorted_search_of_no_hits_answers_field_docs_without_formats() {
    // `EmptyTopDocsCollectorContext` answers `size: 0` with no formats.
    let (_stub, handlers, mut asked) = setup(3);
    let recorded = request("query_request_sort");
    let source = recorded.source.as_ref().unwrap();
    let mut inner = source.source().clone();
    inner.size = 0;
    asked.source = Some(SearchSource::new(&inner, source.options()).unwrap());
    let result = query(&handlers, &asked).expect("served");
    assert!(matches!(result.top_docs.hits, TopHits::Fields { .. }));
    assert_eq!(result.sort_value_formats, None);
}
