//! docs/specs/hybrid-query: the `hybrid` query end to end on one shard, with
//! the normalization-processor held in memory. The stock answers, over one and
//! several shards, are the compat fixtures'; these cover what depends on this
//! node's own rules.

use std::collections::HashMap;
use std::sync::Arc;

use crate::search_pipeline::Held;
use crate::support::{Node, request, start};

const FUSE: &str = r#"{"phase_results_processors":[{"normalization-processor":{}}]}"#;
const THREE: &str = r#"{"phase_results_processors":[{"normalization-processor":{"combination":{"technique":"arithmetic_mean","parameters":{"weights":[0.2,0.3,0.5]}}}}]}"#;
const RANK: &str = r#"{"phase_results_processors":[{"score-ranker-processor":{"combination":{"technique":"rrf","rank_constant":10}}}]}"#;
const RANK_THREE: &str = r#"{"phase_results_processors":[{"score-ranker-processor":{"combination":{"technique":"rrf","parameters":{"weights":[0.2,0.3,0.5]}}}}]}"#;
const WITH_FILTER: &str = r#"{"request_processors":[{"filter_query":{"query":{"term":{"tag":"animal"}}}}],"phase_results_processors":[{"normalization-processor":{}}],"response_processors":[{"truncate_hits":{"target_size":1}}]}"#;

const FOX: &str = r#"{"match":{"title":"fox"}}"#;
const BROWN: &str = r#"{"match":{"title":"brown"}}"#;

fn node() -> Node {
    let node = start();
    let held = Held(HashMap::from([
        ("fuse", FUSE),
        ("three", THREE),
        ("rank", RANK),
        ("rank_three", RANK_THREE),
        ("filtered", WITH_FILTER),
        ("plain", crate::search_pipeline::CUT),
    ]));
    assert!(node.service.set_search_pipelines(
        Arc::new(held),
        Arc::new(std::sync::atomic::AtomicBool::new(true))
    ));
    node
}

fn search(node: &Node, pipeline: &str, body: &str) -> (u16, String) {
    let r = request(
        node.addr(),
        "POST",
        &format!("/compat-term/_search?search_pipeline={pipeline}"),
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

fn hybrid(extra: &str) -> String {
    format!(r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]{extra}}}}},"size":10}}"#)
}

fn ids(body: &str) -> Vec<String> {
    body.split(r#""_id":""#)
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap_or_default().to_owned())
        .collect()
}

fn total(body: &str) -> Option<u64> {
    let (_, rest) = body.split_once(r#""total":{"value":"#)?;
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

fn scores(body: &str) -> Vec<f64> {
    body.split(r#""_score":"#)
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == 'E' || *c == '-')
                .collect::<String>()
                .parse()
                .expect("a score")
        })
        .collect()
}

// AC-1
#[test]
fn a_hybrid_search_answers_every_document_a_sub_query_matches_best_first() {
    let node = node();
    let (s, body) = search(&node, "fuse", &hybrid(""));
    assert_eq!(s, 200, "{body}");
    let got = ids(&body);
    assert_eq!(got.len(), 3, "{body}");
    assert_eq!(total(&body), Some(3), "{body}");
    // Document 1 matches both sub-queries and 4 and 5 one each.
    assert_eq!(got.first().map(String::as_str), Some("1"), "{body}");
    let found = scores(&body);
    assert!(found.windows(2).all(|w| w[0] >= w[1]), "{found:?}");
    assert!(found.iter().all(|s| *s > 0.0 && *s <= 1.0), "{found:?}");
    assert!(
        body.contains(&format!(r#""max_score":{}"#, found[0])),
        "{body}"
    );
}

// AC-2
#[test]
fn a_depth_keeps_that_many_hits_a_sub_query_and_the_total_still_counts_every_match() {
    let node = node();
    let (s, body) = search(&node, "fuse", &hybrid(r#","pagination_depth":1"#));
    assert_eq!(s, 200, "{body}");
    assert_eq!(ids(&body).len(), 2, "one hit from each sub-query: {body}");
    assert_eq!(total(&body), Some(3), "{body}");
    // Without a depth the search's size is the depth.
    let sized = r#"{"query":{"hybrid":{"queries":[{"match":{"title":"fox"}},{"match":{"title":"brown"}}]}},"size":1}"#;
    let (s, body) = search(&node, "fuse", sized);
    assert_eq!(s, 200, "{body}");
    assert_eq!(ids(&body).len(), 1, "{body}");
    assert_eq!(total(&body), Some(3), "{body}");
}

// AC-3
#[test]
fn a_page_past_the_first_needs_a_depth() {
    let node = node();
    let body = r#"{"query":{"hybrid":{"queries":[{"match":{"title":"fox"}},{"match":{"title":"brown"}}]}},"from":1,"size":1}"#;
    let (s, refused) = search(&node, "fuse", body);
    assert_eq!(s, 400, "{refused}");
    assert!(
        refused.contains("pagination_depth param is missing in the search request"),
        "{refused}"
    );
    let with = body.replace(r#"]}},"#, r#"],"pagination_depth":5}},"#);
    let (s, page) = search(&node, "fuse", &with);
    assert_eq!(s, 200, "{page}");
    assert_eq!(ids(&page).len(), 1, "{page}");
    assert_eq!(total(&page), Some(3), "{page}");
}

// AC-4
#[test]
fn a_hybrid_search_needs_a_normalization_processor() {
    let node = node();
    let (s, none) = search(&node, "_none", &hybrid(""));
    assert_eq!(s, 400, "{none}");
    assert!(none.contains("normalization-processor"), "{none}");
    let (s, plain) = search(&node, "plain", &hybrid(""));
    assert_eq!(s, 400, "a pipeline without one is no pipeline: {plain}");
}

// AC-5
#[test]
fn what_is_not_fused_is_refused_by_name() {
    let node = node();
    for (name, extra) in [
        (
            "sort by score alone, ascending",
            r#","sort":[{"_score":"asc"}]"#,
        ),
        (
            "min_score with a sort",
            r#","sort":[{"year":"asc"}],"min_score":0.1"#,
        ),
        (
            "search_after without a sort by fields",
            r#","search_after":[1]"#,
        ),
        ("explain", r#","explain":true"#),
        (
            "collapse with a sort",
            r#","collapse":{"field":"tag"},"sort":[{"year":"asc"}]"#,
        ),
        (
            "collapse with inner_hits",
            r#","collapse":{"field":"tag","inner_hits":{"name":"g"}}"#,
        ),
    ] {
        let body = format!(r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}}{extra}}}"#);
        let (s, refused) = search(&node, "fuse", &body);
        assert_eq!(s, 501, "{name}: {refused}");
        assert!(refused.contains(&format!("[{name}]")), "{name}: {refused}");
    }
}

// AC-6
#[test]
fn weights_must_fit_the_sub_queries_and_the_failure_is_the_phase() {
    let node = node();
    let (s, refused) = search(&node, "three", &hybrid(""));
    assert_eq!(s, 400, "{refused}");
    assert!(
        refused.contains("The phase has failed")
            && refused.contains("number of weights [3] must match number of sub-queries [2]"),
        "{refused}"
    );
}

// AC-7
#[test]
fn a_hybrid_query_is_the_top_level_query_only() {
    let node = node();
    let body = format!(r#"{{"query":{{"bool":{{"must":[{{"hybrid":{{"queries":[{FOX}]}}}}]}}}}}}"#);
    let (s, refused) = search(&node, "fuse", &body);
    assert_eq!(s, 400, "{refused}");
    assert!(refused.contains("top-level query"), "{refused}");
}

// AC-8
#[test]
fn a_pipeline_with_a_normalization_processor_leaves_other_searches_alone() {
    let node = node();
    let plain = r#"{"query":{"match":{"title":"fox"}},"size":10}"#;
    let (s, through) = search(&node, "fuse", plain);
    let (_, bare) = search(&node, "_none", plain);
    assert_eq!(s, 200, "{through}");
    assert_eq!(scores(&through), scores(&bare));
}

// AC-10
#[test]
fn the_pipeline_s_other_processors_run_around_the_fusion() {
    let node = node();
    let (s, body) = search(&node, "filtered", &hybrid(""));
    assert_eq!(s, 200, "{body}");
    // The filter keeps animals (documents 1 and 5), and the cut keeps one.
    assert_eq!(ids(&body).len(), 1, "{body}");
    assert_eq!(total(&body), Some(2), "{body}");
}

// AC-11
#[test]
fn a_total_turned_off_is_not_written() {
    let node = node();
    let body = hybrid("").replace(r#""size":10"#, r#""size":10,"track_total_hits":false"#);
    let (s, body) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{body}");
    assert_eq!(total(&body), None, "{body}");
    assert_eq!(ids(&body).len(), 3, "{body}");
}

// AC-16
#[test]
fn a_hybrid_item_of_a_multi_search_is_fused_and_gated_as_a_search_is() {
    let node = node();
    let item = |pipeline: &str| {
        format!(
            "{{}}\n{}\n",
            hybrid("").replacen('{', &format!(r#"{{"search_pipeline":"{pipeline}","#), 1)
        )
    };
    let ask = |pipeline: &str| {
        let r = request(
            node.addr(),
            "POST",
            "/compat-term/_msearch",
            Some(item(pipeline).as_bytes()),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        r.text()
    };
    let fused = ask("fuse");
    let (_, alone) = search(&node, "fuse", &hybrid(""));
    assert_eq!(scores(&fused), scores(&alone), "{fused}");
    assert!(!scores(&fused).is_empty(), "{fused}");
    let refused = ask("three");
    assert!(refused.contains("number of weights [3]"), "{refused}");
    assert!(refused.contains(r#""status":400"#), "{refused}");
}

// docs/specs/hybrid-rrf AC-1, AC-3, AC-4
#[test]
fn a_score_ranker_fuses_by_reciprocal_rank_over_the_sub_queries() {
    let node = node();
    let (s, body) = search(&node, "rank", &hybrid(""));
    assert_eq!(s, 200, "{body}");
    assert_eq!(total(&body), Some(3), "{body}");
    let found = scores(&body);
    // Document 1 is in both sub-queries (first in one, second in the other),
    // so it scores a rank in each and no other document can reach it.
    assert_eq!(ids(&body).first().map(String::as_str), Some("1"), "{body}");
    let one = |rank: f64| 1.0 / (10.0 + rank + 1.0);
    for (got, want) in found.iter().zip([one(0.0) + one(1.0), one(0.0), one(1.0)]) {
        assert!((got - want).abs() < 1e-6, "{found:?}");
    }
    assert!(found.windows(2).all(|w| w[0] >= w[1]), "{found:?}");
}

// docs/specs/hybrid-rrf AC-6
#[test]
fn rrf_weights_must_fit_the_sub_queries() {
    let node = node();
    let (s, body) = search(&node, "rank_three", &hybrid(""));
    assert_eq!(s, 400, "{body}");
    assert!(body.contains("The phase has failed"), "{body}");
}

/// The `doc_count`s of a response, summed.
fn doc_counts(body: &str) -> u64 {
    body.split(r#""doc_count":"#)
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse::<u64>()
                .expect("a count")
        })
        .sum()
}

// AC-1, AC-2
#[test]
fn aggregations_cover_every_document_a_sub_query_matches_not_the_page() {
    let node = node();
    let aggs = r#""aggs":{"t":{"terms":{"field":"tag"}},"n":{"value_count":{"field":"year"}}}"#;
    let body = |hybrid_extra: &str, extra: &str| {
        format!(
            r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]{hybrid_extra}}}}},{extra}{aggs}}}"#
        )
    };
    // A page of one and a depth of one still count the three matches.
    let (s, found) = search(
        &node,
        "fuse",
        &body(r#","pagination_depth":1"#, r#""size":1,"#),
    );
    assert_eq!(s, 200, "{found}");
    assert_eq!(ids(&found).len(), 1, "{found}");
    assert_eq!(doc_counts(&found), 3, "{found}");
    assert!(found.contains(r#""n":{"value":3}"#), "{found}");
    // With the total off the aggregations are still written.
    let (s, found) = search(&node, "fuse", &body("", r#""track_total_hits":false,"#));
    assert_eq!(s, 200, "{found}");
    assert_eq!(total(&found), None, "{found}");
    assert_eq!(doc_counts(&found), 3, "{found}");
    // Without any, none are written.
    let (_, plain) = search(&node, "fuse", &hybrid(""));
    assert!(!plain.contains("aggregations"), "{plain}");
}

// AC-1, AC-2
#[test]
fn a_min_score_cuts_the_fused_scores_and_the_total_counts_what_passes() {
    let node = node();
    let with = |min: &str| {
        format!(
            r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"min_score":{min},"size":10}}"#
        )
    };
    let (s, all) = search(&node, "fuse", &with("0"));
    assert_eq!(s, 200, "{all}");
    assert_eq!(ids(&all).len(), 3, "{all}");
    assert_eq!(total(&all), Some(3), "{all}");
    // Fused scores are at most 1, so nothing reaches 5.
    let (s, none) = search(&node, "fuse", &with("5"));
    assert_eq!(s, 200, "{none}");
    assert!(ids(&none).is_empty(), "{none}");
    assert_eq!(total(&none), Some(0), "{none}");
    // Between the best and the worst fused score only some pass.
    let best = scores(&all).into_iter().fold(f64::MIN, f64::max);
    let worst = scores(&all).into_iter().fold(f64::MAX, f64::min);
    assert!(worst < best, "{all}");
    let (_, some) = search(&node, "fuse", &with(&format!("{best}")));
    assert!(!ids(&some).is_empty() && ids(&some).len() < 3, "{some}");
    assert_eq!(total(&some), Some(ids(&some).len() as u64), "{some}");
}

// AC-1
#[test]
fn a_highlight_marks_the_terms_of_every_sub_query() {
    let node = node();
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"highlight":{{"fields":{{"title":{{}}}}}},"size":10}}"#
    );
    let (s, found) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{found}");
    assert_eq!(
        found.matches(r#""highlight":"#).count(),
        ids(&found).len(),
        "{found}"
    );
    assert!(
        found.contains("<em>fox</em>") && found.contains("<em>brown</em>"),
        "{found}"
    );
}

// AC-1
#[test]
fn only_the_hits_a_sub_query_s_terms_mark_are_highlighted_with_them() {
    let node = node();
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"highlight":{{"fields":{{"title":{{}}}}}},"size":10}}"#
    );
    let (_, found) = search(&node, "fuse", &body);
    // Every hit one of the sub-queries matched is marked with its own terms.
    for hit in found.split(r#""_id":""#).skip(1) {
        let marked = hit.contains("<em>fox</em>") || hit.contains("<em>brown</em>");
        assert!(marked && hit.contains(r#""highlight":"#), "{hit}");
    }
}

fn years(body: &str) -> Vec<i64> {
    body.split(r#""sort":["#)
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect::<String>()
                .parse()
                .expect("a sort value")
        })
        .collect()
}

// AC-1
#[test]
fn a_field_sort_orders_the_sub_queries_own_hits_and_fuses_nothing() {
    let node = node();
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"sort":[{{"year":"asc"}}],"size":10}}"#
    );
    let (s, found) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{found}");
    assert_eq!(ids(&found).len(), 3, "{found}");
    assert_eq!(total(&found), Some(3), "{found}");
    let y = years(&found);
    assert_eq!(y.len(), 3, "{found}");
    assert!(y.windows(2).all(|w| w[0] <= w[1]), "{y:?}");
    assert!(found.contains(r#""_score":null"#), "{found}");
}

// AC-2
#[test]
fn a_sorted_hybrid_search_pages_by_search_after() {
    let node = node();
    let first = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"sort":[{{"year":"asc"}}],"size":1}}"#
    );
    let (s, one) = search(&node, "fuse", &first);
    assert_eq!(s, 200, "{one}");
    assert_eq!(ids(&one).len(), 1, "{one}");
    assert_eq!(total(&one), Some(3), "{one}");
    let after = one
        .split_once(r#""sort":["#)
        .and_then(|(_, r)| r.split_once(']'))
        .map(|(v, _)| v.to_owned())
        .expect("sort values");
    let next = first.replace(
        r#""size":1"#,
        &format!(r#""size":10,"search_after":[{after}]"#),
    );
    let (s, rest) = search(&node, "fuse", &next);
    assert_eq!(s, 200, "{rest}");
    assert_eq!(ids(&rest).len(), 2, "{rest}");
    assert_eq!(
        total(&rest),
        Some(3),
        "a page past the cursor still counts every match: {rest}"
    );
    assert!(!ids(&rest).contains(&ids(&one)[0]), "{rest}");
}

// AC-1
#[test]
fn a_collapse_keeps_the_best_fused_hit_of_each_group_and_the_total_counts_every_match() {
    let node = node();
    let plain = hybrid("");
    let (_, all) = search(&node, "fuse", &plain);
    let body = plain.replace(r#""size":10"#, r#""collapse":{"field":"tag"},"size":10"#);
    let (s, grouped) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{grouped}");
    assert_eq!(total(&grouped), total(&all), "{grouped}");
    assert!(ids(&grouped).len() < ids(&all).len(), "{grouped}");
    // The best hit overall leads its group, and each hit carries the key.
    assert_eq!(ids(&grouped).first(), ids(&all).first(), "{grouped}");
    assert_eq!(
        grouped.matches(r#""fields":{"tag":["#).count(),
        ids(&grouped).len(),
        "{grouped}"
    );
    let tags: Vec<&str> = grouped
        .split(r#""tag":[""#)
        .skip(1)
        .filter_map(|r| r.split('"').next())
        .collect();
    let mut once = tags.clone();
    once.sort_unstable();
    once.dedup();
    assert_eq!(once.len(), tags.len(), "one hit a group: {tags:?}");
}
