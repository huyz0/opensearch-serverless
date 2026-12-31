//! The search phases' edges: a reader answering a top the coordinator would
//! merge wrong, timeouts without partial results, windows, and the fields a
//! fetched hit carries.

use oss_stock_wire::GenericValue;
use oss_stock_wire::search::actions::QUERY;
use oss_stock_wire::search::{SearchSource, ShardSearchRequest, TopHits};
use oss_transport::actions::search_shard::hit_options::{Sort, SortOrder};
use oss_transport::actions::search_shard::{HitOptions, Source};

use super::Top;
use super::search_tests::{ILLEGAL_STATE, bytes_of, fetch, free, ids, query, setup};
use super::tests::{ILLEGAL_ARGUMENT, call, kind, message};

/// `asked` with its source changed by `change`, the query match-all (the
/// only one a source built here encodes).
fn with_source(
    asked: &ShardSearchRequest,
    options: &HitOptions,
    change: impl FnOnce(&mut Source),
) -> ShardSearchRequest {
    let mut source = asked.source.as_ref().unwrap().source().clone();
    source.query = None;
    change(&mut source);
    let mut changed = asked.clone();
    changed.source = Some(SearchSource::new(&source, options).unwrap());
    changed
}

fn top(scores: &[f32], max_score: Option<f32>) -> Top {
    Top {
        total: 9,
        exact: true,
        max_score,
        scores: scores.to_vec(),
        timed_out: false,
        terminated_early: None,
        aggregations: Vec::new(),
        sorted: None,
    }
}

#[test]
fn a_top_the_coordinator_would_merge_wrong_fails_the_shard() {
    let cases = [
        (top(&[1.0, 2.0], Some(2.0)), "out of score order"),
        (top(&[2.0, f32::NAN], Some(2.0)), "out of score order"),
        (top(&[2.0, 1.0], Some(3.0)), "out of score order"),
        (top(&[2.0], None), "out of score order"),
        (
            Top {
                total: 1,
                ..top(&[2.0, 1.0], Some(2.0))
            },
            "a total short of its hits",
        ),
        (top(&[1.0; 11], Some(1.0)), "11 hits for a window of 10"),
    ];
    for (answer, named) in cases {
        let (stub, handlers, asked) = setup(1);
        stub.answer_top(answer);
        let e = query(&handlers, &asked).expect_err(named);
        assert_eq!(kind(&e), Some(ILLEGAL_STATE), "{named}");
        assert!(message(&e).contains(named), "{named}: {e:?}");
    }
    let (stub, handlers, asked) = setup(1);
    stub.answer_top(top(&[2.0, 2.0, 1.0], Some(2.0)));
    query(&handlers, &asked).expect("ties are in order");
}

#[test]
fn an_exact_total_asked_and_a_lower_bound_answered_fails_the_shard() {
    let (stub, handlers, asked) = setup(1);
    let exact = with_source(&asked, &HitOptions::default(), |s| {
        s.track_total_hits_up_to = Some(i32::MAX);
    });
    stub.answer_top(Top {
        exact: false,
        ..top(&[1.0], Some(1.0))
    });
    let e = query(&handlers, &exact).expect_err("a lower bound");
    assert!(message(&e).contains("lower bound"), "{e:?}");
    let result = query(&handlers, &asked).expect("10,000 accepts a lower bound");
    assert!(result.top_docs.total.lower_bound);
}

#[test]
fn a_timed_out_search_is_partial_only_where_partial_results_are_accepted() {
    let (stub, handlers, mut asked) = setup(1);
    stub.answer_top(Top {
        timed_out: true,
        ..top(&[1.0], Some(1.0))
    });
    let result = query(&handlers, &asked).expect("partial results accepted");
    assert!(result.timed_out);
    asked.allow_partial_search_results = false;
    let e = query(&handlers, &asked).expect_err("not accepted");
    assert_eq!(message(&e), "Time exceeded");
}

#[test]
fn a_fetch_answered_short_fails_never_misnames_hits() {
    let (stub, handlers, asked) = setup(2);
    stub.answer_short_rows();
    let context = query(&handlers, &asked).unwrap().context;
    let e = fetch(&handlers, &context, &[0, 1]).expect_err("short");
    assert!(message(&e).contains("1 rows for 2 hits"), "{e:?}");
}

#[test]
fn a_query_phase_past_from_asks_the_whole_window_and_answers_from() {
    let (stub, handlers, asked) = setup(5);
    let paged = with_source(&asked, &HitOptions::default(), |s| {
        s.from = 2;
        s.size = 2;
    });
    let result = query(&handlers, &paged).unwrap();
    assert_eq!((result.from, result.size), (2, 2));
    let (source, _) = stub.searches().pop().unwrap();
    assert_eq!((source.from, source.size), (0, 4));
    let TopHits::Scores(docs) = &result.top_docs.hits else {
        panic!();
    };
    assert_eq!(docs.len(), 4, "the coordinator skips `from` after merging");
    let fetched = fetch(&handlers, &result.context, &[3, 2]).unwrap();
    assert_eq!(ids(&fetched.hits), vec!["doc-3", "doc-2"]);
}

#[test]
fn size_zero_collects_no_hits_whatever_from_says() {
    let (stub, handlers, asked) = setup(3);
    let counted = with_source(&asked, &HitOptions::default(), |s| {
        s.from = 5;
        s.size = 0;
    });
    let result = query(&handlers, &counted).unwrap();
    let (source, _) = stub.searches().pop().unwrap();
    assert_eq!(source.size, 0);
    assert_eq!(result.top_docs.total.value, 3);
    assert!(!free(&handlers, &result.context), "nothing kept");
}

#[test]
fn a_window_past_ten_thousand_with_the_default_size_is_refused() {
    let (stub, handlers, asked) = setup(1);
    let deep = with_source(&asked, &HitOptions::default(), |s| {
        s.from = 9_995;
        s.size = -1;
    });
    let e = query(&handlers, &deep).expect_err("10,005");
    assert_eq!(kind(&e), Some(ILLEGAL_ARGUMENT));
    assert!(message(&e).contains("[10000] but was [10005]"), "{e:?}");
    assert!(stub.searches().is_empty());
}

#[test]
fn only_a_lone_score_sort_is_no_sort() {
    let (stub, handlers, asked) = setup(1);
    let twice = HitOptions {
        sort: Some(vec![
            Sort::Score(SortOrder::Desc),
            Sort::Score(SortOrder::Desc),
        ]),
        ..HitOptions::default()
    };
    let result = query(&handlers, &with_source(&asked, &twice, |_| {})).expect("sorted");
    assert!(matches!(result.top_docs.hits, TopHits::Fields { .. }));
    assert_eq!(stub.sorts().pop().map(|s| s.len()), Some(2));
}

#[test]
fn a_fetched_hit_carries_its_routing() {
    let (stub, handlers, mut asked) = setup(1);
    stub.put("doc-r", "{}", Some("r1"));
    asked.number_of_shards = 1;
    let answer = call(&handlers, QUERY, &bytes_of(&asked)).unwrap();
    let both = oss_stock_wire::search::QueryFetchSearchResult::read(
        &mut oss_transport::stream::Input::new(&answer),
    )
    .unwrap();
    let hits = &both.fetch.hits.hits;
    assert_eq!(hits[0].meta_fields, Vec::new(), "doc-0 is not routed");
    let routed = &hits[1];
    assert_eq!(routed.id.as_deref(), Some("doc-r"));
    let (name, field) = &routed.meta_fields[0];
    assert_eq!(
        (name.as_str(), field.name.as_str()),
        ("_routing", "_routing")
    );
    assert_eq!(field.values, vec![GenericValue::String("r1".to_owned())]);
}

#[test]
fn a_search_counting_no_total_takes_a_zero_lower_bound_beside_its_hits() {
    let (stub, handlers, asked) = setup(1);
    let uncounted = with_source(&asked, &HitOptions::default(), |s| {
        s.track_total_hits_up_to = Some(-1);
    });
    stub.answer_top(Top {
        total: 0,
        exact: false,
        ..top(&[2.0, 1.0], Some(2.0))
    });
    let result = query(&handlers, &uncounted).expect("no total is counted");
    assert_eq!(result.top_docs.total.value, 0);
    assert!(result.top_docs.total.lower_bound);
    let e = query(&handlers, &asked).expect_err("a total is counted");
    assert!(message(&e).contains("a total short of its hits"), "{e:?}");
}
