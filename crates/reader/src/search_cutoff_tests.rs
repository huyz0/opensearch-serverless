use super::*;

#[test]
fn a_zero_window_uses_leaf_counts_and_stops_before_the_next_leaf() {
    let shard = text_shard();
    let many = search_body(
        &shard,
        r#"{"size":0,"terminate_after":1,"query":{"match_all":{}}}"#,
    )
    .expect("counted");
    assert_eq!(many.total, 10);
    assert_eq!(many.terminated_early, Some(true));
    assert!(many.hits.is_empty());

    // Only the first leaf contains n=1. Reaching the cutoff there still
    // terminates when the collector tries to open the next leaf.
    let one = search_body(
        &shard,
        r#"{"size":0,"terminate_after":1,"query":{"term":{"n":1}}}"#,
    )
    .expect("counted");
    assert_eq!(one.total, 1);
    assert_eq!(one.terminated_early, Some(true));
}

#[test]
fn zero_size_cutoff_does_not_reserve_hit_slots_for_from() {
    let shard = text_shard();
    let first = parse_chunks([br#"{"size":0,"terminate_after":1}"#.as_slice()]).expect("first");
    let later =
        parse_chunks([br#"{"from":20,"size":0,"terminate_after":1}"#.as_slice()]).expect("later");
    assert_eq!(
        super::hits_bytes(&later, &shard),
        super::hits_bytes(&first, &shard)
    );
}

#[test]
fn zero_size_cutoff_reserves_for_each_point_scorer() {
    let shard = text_shard();
    let parse = |source: &str| parse_chunks([source.as_bytes()]).expect("count source");
    let none = parse(r#"{"size":0,"terminate_after":1}"#);
    let points = parse(
        r#"{"size":0,"terminate_after":1,"query":{"bool":{"filter":[
        {"range":{"n":{"gte":3}}},{"range":{"n":{"lte":8}}}]}}}"#,
    );
    let docs = usize::try_from(shard.reader.max_doc()).expect("docs");
    let reserve = |source| crate::search_terminate::count_scratch(source, &shard);
    assert!(reserve(&points) >= reserve(&none).saturating_add(docs.div_ceil(8).saturating_mul(2)));
}

#[test]
fn zero_size_cutoff_reserves_for_multivalued_points_in_numeric_terms() {
    let shard = test_shard(Spec::new("point-set-cutoff", 20).with_multi_values());
    let source = |src: &str| parse_chunks([src.as_bytes()]).expect("query");
    let range = source(r#"{"size":0,"terminate_after":1,"query":{"range":{"mv":{"gte":1}}}}"#);
    let set = source(r#"{"size":0,"terminate_after":1,"query":{"terms":{"mv":[1,2]}}}"#);
    let reserve = |s| crate::search_terminate::count_scratch(s, &shard);
    let minimum = usize::try_from(shard.reader.max_doc())
        .expect("docs")
        .saturating_mul(2 * 4 * size_of::<i32>());
    assert!(reserve(&set) >= reserve(&range).saturating_add(minimum));
}

#[test]
fn stock_cutoff_uses_the_wrapped_weight_without_function_min_score() {
    let shard = test_shard(Spec::new("function-score-cutoff", 20));
    let hits = search_body(
        &shard,
        r#"{"size":0,"terminate_after":1,"query":{"function_score":{"query":{"match_all":{}},"functions":[{"weight":2}]}}}"#,
    ).expect("counted");
    assert_eq!((hits.total, hits.terminated_early), (20, Some(true)));
}

#[test]
fn stock_cutoff_keeps_a_zero_window_for_collapse_and_rescore() {
    let shard = test_shard(Spec::new("empty-top-window", 20));
    for extra in [
        r#""collapse":{"field":"tag"}"#,
        r#""rescore":{"window_size":10,"query":{"rescore_query":{"match_all":{}}}}"#,
    ] {
        // ALLOC: one short JSON fixture per case.
        let body = format!(
            r#"{{"size":0,"terminate_after":1,"query":{{"term":{{"tag":"t0"}}}},{extra}}}"#
        );
        let hits = search_body(&shard, &body).expect("counted");
        assert_eq!(
            (hits.total, hits.terminated_early),
            (2, Some(true)),
            "{body}"
        );
        assert!(hits.hits.is_empty());
    }
}

#[test]
fn numeric_weights_count_the_visited_leaf_past_a_cutoff() {
    let shard = text_shard();
    for query in [
        r#"{"range":{"n":{"gte":10,"lt":20}}}"#,
        r#"{"bool":{"must":[{"range":{"n":{"gte":10,"lt":20}}},{"exists":{"field":"n"}}]}}"#,
    ] {
        // ALLOC: one short JSON fixture per case.
        let body = format!(r#"{{"size":0,"terminate_after":1,"query":{query}}}"#);
        let hits = search_body(&shard, &body).expect("counted");
        assert_eq!(hits.total, 10, "{body}");
        assert_eq!(hits.terminated_early, Some(true));
        assert!(hits.hits.is_empty());
    }
}

#[test]
fn stock_cutoff_outside_a_multivalued_point_leaf_does_not_shortcut_a_union() {
    let shard = test_shard(
        Spec::new("point-count", 40)
            .segments_of(20)
            .with_multi_values(),
    );
    let hits = search_body(
        &shard,
        r#"{"size":0,"terminate_after":1,"query":{"bool":{"should":[
            {"term":{"tag":"t0"}},{"range":{"mv":{"gte":1020,"lte":1022}}}]}}}"#,
    )
    .expect("counted");
    assert_eq!((hits.total, hits.terminated_early), (1, Some(true)));
}

#[test]
fn stock_cutoff_deduplicates_required_filters_before_counting() {
    let shard = test_shard(Spec::new("duplicate-filter", 20));
    let hits = search_body(
        &shard,
        r#"{"size":0,"terminate_after":1,"query":{"bool":{"filter":[
            {"term":{"tag":"t0"}},{"term":{"tag":"t0"}}]}}}"#,
    )
    .expect("counted");
    assert_eq!((hits.total, hits.terminated_early), (2, Some(true)));
}

#[test]
fn zero_window_cutoff_counts_only_scores_that_meet_the_minimum() {
    let shard = test_shard(Spec::new("zero-window-score", 20));
    for (min, total, terminated) in [(1, 1, true), (2, 0, false)] {
        // ALLOC: one short JSON fixture per case.
        let body = format!(
            r#"{{"size":0,"terminate_after":1,"query":{{"match_all":{{}}}},"min_score":{min}}}"#
        );
        let got = search_body(&shard, &body).expect("counts");
        assert_eq!((got.total, got.terminated_early), (total, Some(terminated)));
        assert!(got.hits.is_empty());
    }
}
