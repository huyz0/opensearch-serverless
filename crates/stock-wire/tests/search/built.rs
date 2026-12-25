//! Values built in Rust encode to the bytes Java wrote.

use super::*;

#[test]
fn a_can_match_request_built_here_is_the_recorded_bytes() {
    let source = Source {
        query: Some(Node {
            query: Query::MatchAll,
            boost: 1.0,
            name: None,
        }),
        from: -1,
        size: 0,
        min_score: None,
        terminate_after: 0,
        timeout_millis: None,
        track_total_hits_up_to: None,
        fetch_source: None,
        aggregations: Vec::new(),
        pipelines: Vec::new(),
    };
    let request = ShardSearchRequest {
        parent: parent(),
        shard: shard(),
        search_type: SearchType::QueryThenFetch,
        number_of_shards: 3,
        scroll: None,
        source: Some(SearchSource::new(&source, &HitOptions::default()).unwrap()),
        alias_filter: Default::default(),
        index_boost: 1.0,
        now_millis: 1_735_000_000_000,
        request_cache: None,
        inbound_network_time: 0,
        outbound_network_time: 0,
        cluster_alias: None,
        allow_partial_search_results: true,
        index_routings: Vec::new(),
        preference: None,
        can_return_null_response_if_match_no_docs: false,
        bottom_sort_values: None,
        reader_id: None,
        keep_alive: None,
        original_indices: original(),
    };
    let bytes = row("can_match_request");
    assert_eq!(encode(|o| request.write(o)), bytes);
    assert_eq!(
        ShardSearchRequest::read(&mut Input::new(&bytes)).unwrap(),
        request
    );
}

#[test]
fn fetch_requests_built_here_are_the_recorded_bytes() {
    let fetch = ShardFetchSearchRequest {
        fetch: ShardFetchRequest {
            parent: TaskId::EMPTY,
            context: context(12),
            doc_ids: vec![2],
            last_emitted_doc: Some(LastEmittedDoc::Field(FieldDoc {
                fields: vec![
                    SortValue::Long(10),
                    SortValue::Bytes(b"b".to_vec()),
                    SortValue::Null,
                    SortValue::Double(1.5),
                    SortValue::BigInteger("18446744073709551615".into()),
                ],
                doc: ScoreDoc {
                    doc: 9,
                    score: f32::NAN,
                },
            })),
        },
        original_indices: original(),
        request: None,
        rescore_doc_ids: RescoreDocIds::default(),
    };
    assert_eq!(encode(|o| fetch.write(o)), row("fetch_request_field_doc"));

    let scroll = ShardFetchRequest {
        parent: TaskId::EMPTY,
        context: ContextId {
            session: "session-b".into(),
            id: 3,
        },
        doc_ids: vec![0, 5],
        last_emitted_doc: None,
    };
    assert_eq!(encode(|o| scroll.write(o)), row("fetch_scroll_request"));

    let read = ShardFetchSearchRequest::read(&mut Input::new(&row("fetch_request"))).unwrap();
    assert_eq!(read.fetch.doc_ids, [4, 1, 9]);
    assert_eq!(
        read.fetch.last_emitted_doc,
        Some(LastEmittedDoc::Score(ScoreDoc { doc: 9, score: 1.5 }))
    );
    assert_eq!(read.rescore_doc_ids, RescoreDocIds(vec![(0, vec![1, 2])]));
    assert!(read.request.is_some());
}

#[test]
fn small_messages_built_here_are_the_recorded_bytes() {
    let free = FreeContextRequest {
        parent: TaskId::EMPTY,
        context: context(11),
        original_indices: Some(original()),
    };
    assert_eq!(encode(|o| free.write(o)), row("free_context_request"));
    let scroll = FreeContextRequest {
        parent: TaskId::EMPTY,
        context: ContextId {
            session: "session-b".into(),
            id: 3,
        },
        original_indices: None,
    };
    assert_eq!(
        encode(|o| scroll.write(o)),
        row("free_context_scroll_request")
    );
    for freed in [true, false] {
        let name = format!("free_context_response_{freed}");
        assert_eq!(
            encode(|o| FreeContextResponse { freed }.write(o)),
            row(&name)
        );
    }
    let can = CanMatchResponse {
        can_match: true,
        min_max: None,
    };
    assert_eq!(encode(|o| can.write(o)), row("can_match_response"));
    let range = CanMatchResponse {
        can_match: false,
        min_max: Some((SortValue::Long(1), SortValue::Long(99))),
    };
    assert_eq!(
        encode(|o| range.write(o)),
        row("can_match_response_min_max")
    );
    assert_eq!(
        encode(|o| QuerySearchResult::Null.write(o)),
        row("query_result_null")
    );
}

#[test]
fn a_sorted_query_result_built_here_is_the_recorded_bytes() {
    let result = QuerySearchResult::Result(Box::new(QueryResult {
        context: context(11),
        from: 5,
        size: 2,
        sort_value_formats: Some(vec![DocValueFormat::Raw, DocValueFormat::Raw]),
        top_docs: TopDocs {
            total: TotalHits {
                value: 5,
                lower_bound: true,
            },
            max_score: f32::NAN,
            hits: TopHits::Fields {
                fields: sort_fields(),
                docs: vec![
                    FieldDoc {
                        fields: vec![SortValue::Long(10), SortValue::Bytes(b"abc".to_vec())],
                        doc: ScoreDoc {
                            doc: 1,
                            score: f32::NAN,
                        },
                    },
                    FieldDoc {
                        fields: vec![SortValue::Long(9), SortValue::Null],
                        doc: ScoreDoc {
                            doc: 4,
                            score: f32::NAN,
                        },
                    },
                ],
            },
        },
        aggregations: None,
        timed_out: true,
        terminated_early: Some(true),
        service_time_ewma: -1,
        node_queue_size: -1,
        request: None,
        rescore_doc_ids: RescoreDocIds(vec![(1, vec![3])]),
    }));
    assert_eq!(encode(|o| result.write(o)), row("query_result_sorted"));
}

#[test]
fn fetch_results_built_here_are_the_recorded_bytes() {
    let empty = FetchSearchResult {
        context: context(12),
        hits: SearchHits {
            total: None,
            max_score: f32::NAN,
            hits: Vec::new(),
            sort_fields: None,
            collapse_field: None,
            collapse_values: None,
        },
    };
    assert_eq!(encode(|o| empty.write(o)), row("fetch_result_empty"));

    let mut hit = SearchHit::new(Some("doc-3".into()));
    hit.score = 2.5;
    hit.source = b"{}".to_vec();
    let fetch = FetchSearchResult {
        context: context(11),
        hits: SearchHits {
            total: Some(TotalHits {
                value: 1,
                lower_bound: false,
            }),
            max_score: 2.5,
            hits: vec![hit],
            sort_fields: None,
            collapse_field: None,
            collapse_values: None,
        },
    };
    let recorded = row("query_fetch_result");
    let both = QueryFetchSearchResult::read(&mut Input::new(&recorded)).unwrap();
    let mut query = encode(|o| both.query.write(o));
    query.extend(encode(|o| fetch.write(o)));
    assert_eq!(query, recorded);
}
