//! Decoded rows keep every field, and what is not ported is refused by name.

use super::*;

#[test]
fn the_full_request_keeps_every_field() {
    let request = ShardSearchRequest::read(&mut Input::new(&row("query_request_full"))).unwrap();
    assert_eq!(request.number_of_shards, 3);
    assert_eq!(request.scroll.map(|s| (s.duration, s.unit)), Some((1, 4)));
    // A search with no body still carries an empty source.
    let source = request.source.as_ref().unwrap().source();
    assert!(source.query.is_none());
    assert_eq!((source.from, source.size), (-1, -1));
    assert_eq!(request.alias_filter.aliases, ["logs-alias"]);
    let filter = request.alias_filter.filter.as_ref().unwrap();
    // The filter's bytes are the named writeable as recorded: its name first.
    assert_eq!(&filter.bytes()[..5], b"\x04term");
    let bytes = row("query_request_full");
    assert!(
        bytes
            .windows(filter.bytes().len())
            .any(|w| w == filter.bytes())
    );
    assert!(matches!(&filter.query().query, Query::Term { field, .. } if field == "tenant"));
    assert_eq!(request.index_boost, 2.0);
    assert_eq!(request.request_cache, Some(true));
    assert_eq!(
        (request.inbound_network_time, request.outbound_network_time),
        (5, 7)
    );
    assert_eq!(request.cluster_alias.as_deref(), Some("remote1"));
    assert!(!request.allow_partial_search_results);
    assert_eq!(request.index_routings, ["r1", "r2"]);
    assert_eq!(request.preference.as_deref(), Some("_local"));
    assert!(request.can_return_null_response_if_match_no_docs);
    let bottom = request.bottom_sort_values.unwrap();
    assert_eq!(
        bottom.raw,
        [SortValue::Long(42), SortValue::Bytes(b"x".to_vec())]
    );
    assert_eq!(
        bottom.formatted,
        [SortValue::Long(42), SortValue::String("x".into())]
    );
    assert_eq!(bottom.formats, [DocValueFormat::Raw, DocValueFormat::Raw]);
    assert_eq!(request.reader_id, Some(context(9)));
    assert_eq!(
        request.keep_alive.map(|k| (k.duration, k.unit)),
        Some((30, 3))
    );
    assert_eq!(request.original_indices.indices, ["logs", "logs-*"]);
}

#[test]
fn the_basic_request_reads_its_source() {
    let request = ShardSearchRequest::read(&mut Input::new(&row("query_request_basic"))).unwrap();
    let source = request.source.unwrap();
    // The bytes kept are the source as recorded: they sit inside the request
    // and read back to the same view.
    let bytes = row("query_request_basic");
    assert!(source.bytes().len() > 20);
    assert!(
        bytes
            .windows(source.bytes().len())
            .any(|w| w == source.bytes())
    );
    assert_eq!(
        SearchSource::read(&mut Input::new(source.bytes())).unwrap(),
        source
    );
    let source = source.source();
    assert_eq!((source.from, source.size), (0, 10));
    assert_eq!(source.track_total_hits_up_to, Some(10_000));
    assert_eq!(source.timeout_millis, Some(5_000));
    assert!(matches!(
        source.query.as_ref().unwrap().query,
        Query::Bool { .. }
    ));
}

#[test]
fn query_results_by_score_collapse_and_aggregations() {
    let read = |name: &str| match QuerySearchResult::read(&mut Input::new(&row(name))).unwrap() {
        QuerySearchResult::Result(result) => result,
        QuerySearchResult::Null => panic!("{name} is null"),
    };
    let scores = read("query_result_scores");
    assert_eq!(
        scores.top_docs.hits,
        TopHits::Scores(vec![
            ScoreDoc { doc: 3, score: 2.5 },
            ScoreDoc {
                doc: 7,
                score: 1.25
            }
        ])
    );
    assert_eq!(scores.top_docs.total.value, 42);
    assert_eq!(
        (scores.service_time_ewma, scores.node_queue_size),
        (1234, 3)
    );
    assert!(scores.request.is_some());
    assert!(scores.sort_value_formats.is_none());

    let collapsed = read("query_result_collapse");
    let TopHits::Collapse { field, docs, .. } = &collapsed.top_docs.hits else {
        panic!("not collapsed");
    };
    assert_eq!(field, "user");
    assert_eq!(docs[1].1, SortValue::Bytes(b"b".to_vec()));

    let aggs = read("query_result_aggs");
    let bytes = aggs.aggregations.as_deref().unwrap();
    assert!(!bytes.is_empty());
    // The aggregation codecs read these bytes: the recorded `max` named "m".
    let mut input = Input::new(bytes);
    let decoded = oss_stock_wire::aggs::InternalAggregations::read(&mut input).unwrap();
    input.finish("aggregations").unwrap();
    assert_eq!(decoded.aggregations.len(), 1);
    assert_eq!(decoded.aggregations[0].name, "m");
    assert!(matches!(
        decoded.aggregations[0].result,
        oss_stock_wire::aggs::AggResult::Max(ref max) if max.value == 5.0
    ));
}

#[test]
fn fetch_results_keep_every_hit_part() {
    let result = FetchSearchResult::read(&mut Input::new(&row("fetch_result"))).unwrap();
    let hits = &result.hits;
    assert_eq!(
        hits.total,
        Some(TotalHits {
            value: 42,
            lower_bound: true
        })
    );
    assert_eq!(hits.sort_fields.as_deref(), Some(&sort_fields()[..]));
    assert_eq!(hits.collapse_field.as_deref(), Some("user"));
    assert_eq!(
        hits.collapse_values.as_deref(),
        Some(&[SortValue::Bytes(b"kimchy".to_vec()), SortValue::Null][..])
    );
    let full = &hits.hits[0];
    assert_eq!(full.id.as_deref(), Some("doc-3"));
    assert_eq!((full.version, full.seq_no, full.primary_term), (4, 17, 2));
    assert_eq!(full.source, br#"{"user":"kimchy"}"#);
    let explanation = full.explanation.as_ref().unwrap();
    assert_eq!(explanation.details.len(), 2);
    assert!(explanation.details[1].value.is_none());
    assert_eq!(full.document_fields[0].0, "tags");
    assert_eq!(full.meta_fields[0].0, "_routing");
    assert_eq!(
        full.highlight_fields[0].fragments.as_deref(),
        Some(&["<em>kimchy</em>".to_string()][..])
    );
    assert_eq!(
        full.sort_values.raw,
        [SortValue::Long(10), SortValue::Bytes(b"abc".to_vec())]
    );
    assert_eq!(full.matched_queries[0], ("first".to_string(), 1.0));
    assert!(full.matched_queries[1].1.is_nan());
    assert_eq!(
        full.shard,
        Some(ShardTarget {
            node_id: Some("node-2".into()),
            shard: shard(),
            cluster_alias: None,
        })
    );
    let inner: &SearchHits = &full.inner_hits[0].1;
    let nested = inner.hits[0].nested.as_ref().unwrap();
    assert_eq!(
        (nested.field.as_deref(), nested.offset),
        (Some("comments"), 1)
    );
    assert_eq!(
        nested.child.as_ref().unwrap().field.as_deref(),
        Some("replies")
    );
    let plain = &hits.hits[1];
    assert!(plain.score.is_nan() && plain.source.is_empty() && plain.shard.is_none());

    let empty = FetchSearchResult::read(&mut Input::new(&row("fetch_result_empty"))).unwrap();
    assert!(empty.hits.total.is_none() && empty.hits.hits.is_empty());
    let both = QueryFetchSearchResult::read(&mut Input::new(&row("query_fetch_result"))).unwrap();
    assert_eq!(both.fetch.hits.hits[0].source, b"{}");
}

#[test]
fn a_suggest_a_profile_or_dfs_statistics_are_refused_by_name() {
    // A null-free query result whose suggest flag is set: patch the
    // recorded flag right after the aggregations flag.
    let QuerySearchResult::Result(mut result) =
        QuerySearchResult::read(&mut Input::new(&row("query_result_sorted"))).unwrap()
    else {
        panic!("null");
    };
    result.aggregations = None;
    let bytes = encode(|o| QuerySearchResult::Result(result.clone()).write(o));
    let mut prefix = encode(|o| {
        result.context.write(o)?;
        o.vint(result.from)?;
        o.vint(result.size)?;
        o.vint(3)?;
        DocValueFormat::Raw.write(o)?;
        DocValueFormat::Raw.write(o)?;
        result.top_docs.write(o)
    });
    prefix.insert(0, 0); // not null
    assert_eq!(&bytes[..prefix.len()], &prefix[..]);
    let mut suggest = bytes.clone();
    suggest[prefix.len() + 1] = 1;
    assert_eq!(
        QuerySearchResult::read(&mut Input::new(&suggest)).unwrap_err(),
        Error::unsupported("a query result part", "suggest")
    );
    // Profile results follow timed out (1 byte) and terminated early (1).
    let mut profile = bytes;
    profile[prefix.len() + 4] = 1;
    assert_eq!(
        QuerySearchResult::read(&mut Input::new(&profile)).unwrap_err(),
        Error::unsupported("a query result part", "profile")
    );

    let mut fetch = row("fetch_result_empty");
    *fetch.last_mut().unwrap() = 1;
    assert_eq!(
        FetchSearchResult::read(&mut Input::new(&fetch)).unwrap_err(),
        Error::unsupported("a fetch result part", "profile")
    );
    let mut dfs = row("fetch_request_field_doc");
    *dfs.last_mut().unwrap() = 1;
    assert_eq!(
        ShardFetchSearchRequest::read(&mut Input::new(&dfs)).unwrap_err(),
        Error::unsupported("a fetch request part", "aggregated_dfs")
    );
}

#[test]
fn nesting_and_counts_past_the_bytes_are_refused() {
    use oss_stock_wire::search::{Explanation, MAX_DEPTH};
    use oss_transport::WireError;

    // Explanations: each level a match, an empty description and one
    // detail; the innermost has no details and a float value. Values
    // follow the details, so they are appended after the nesting.
    let mut bytes = Vec::new();
    for _ in 0..=MAX_DEPTH {
        bytes.extend_from_slice(&[1, 0, 1]);
    }
    assert!(matches!(
        Explanation::read(&mut Input::new(&bytes), 0),
        Err(Error::Wire(WireError::TooLarge { .. }))
    ));

    // Hits holding one inner hit each, past the bound: a hit is written by
    // hand up to its inner hits, which hold the next level.
    let mut hit_head = Vec::new();
    hit_head.extend_from_slice(&[0x7f, 0xc0, 0, 0]); // score NaN
    hit_head.extend_from_slice(&[0xff; 4]); // no id
    hit_head.push(0); // no nested identity
    hit_head.extend_from_slice(&[0xff; 8]); // version -1
    hit_head.extend_from_slice(&[3, 0, 0]); // seq no -2, term 0, no source
    hit_head.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]); // explanation, maps, sorts, matched, shard
    let hits_head = [0_u8, 0x7f, 0xc0, 0, 0, 1]; // no total, NaN, one hit
    let mut nested = Vec::new();
    for _ in 0..=MAX_DEPTH {
        nested.extend_from_slice(&hits_head);
        nested.extend_from_slice(&hit_head);
        nested.extend_from_slice(&[1, 1, b'i']); // one inner hits entry named "i"
    }
    assert!(matches!(
        SearchHits::read(&mut Input::new(&nested)),
        Err(Error::Wire(WireError::TooLarge { .. }))
    ));

    // A count of 0x7fffffff hits with a few bytes behind it.
    let huge = [0_u8, 0x7f, 0xc0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0x07];
    assert!(matches!(
        SearchHits::read(&mut Input::new(&huge)),
        Err(Error::Wire(WireError::Truncated { .. }))
    ));
}
