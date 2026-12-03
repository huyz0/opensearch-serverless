//! docs/specs/hybrid-sort, hybrid-collapse and hybrid-explain: a hybrid search
//! sorted by a field, collapsed by a field and explained, end to end.

use crate::hybrid::{BROWN, FOX, hybrid, ids, node, search, total};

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

// AC-1
#[test]
fn an_explain_gives_each_hit_the_explanation_of_every_sub_query_under_a_combined_score() {
    let node = node();
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"explain":true,"size":10}}"#
    );
    let (s, found) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{found}");
    let hits = ids(&found).len();
    assert!(hits > 0, "{found}");
    assert_eq!(
        found
            .matches(r#""description":"combined score of:""#)
            .count(),
        hits,
        "{found}"
    );
    // A sub-query that does not match a document is explained too.
    assert!(
        found.contains(r#""description":"no matching term""#),
        "{found}"
    );
    assert!(found.contains("weight(title:fox in"), "{found}");
    // Without it no hit is explained.
    let (_, plain) = search(&node, "fuse", &hybrid(""));
    assert!(!plain.contains("_explanation"), "{plain}");
}

// AC-2
#[test]
fn an_explain_of_a_sub_query_the_node_cannot_explain_is_refused_by_name() {
    let node = node();
    let fs = r#"{"function_score":{"boost_mode":"replace","field_value_factor":{"field":"year"},"query":{"match_all":{}}}}"#;
    let body = format!(r#"{{"query":{{"hybrid":{{"queries":[{FOX},{fs}]}}}},"explain":true}}"#);
    let (s, refused) = search(&node, "fuse", &body);
    assert_eq!(s, 501, "{refused}");
    assert!(
        refused.contains("[explain with a range or other points query]"),
        "{refused}"
    );
}

/// Whether each hit's explanation is the one for that hit: a hit whose title
/// holds "fox" has a weight for that term in it.
fn explanations_belong_to_their_hits(found: &str) -> usize {
    let hits: Vec<&str> = found.split(r#""_id":""#).skip(1).collect();
    for hit in &hits {
        let own = hit.split(r#""_id":""#).next().unwrap_or(hit);
        let fox = own.contains(r#""title":"#) && {
            let title = own.split(r#""title":""#).nth(1).unwrap_or("");
            title.split('"').next().unwrap_or("").contains("fox")
        };
        assert_eq!(own.contains("weight(title:fox in"), fox, "{own}");
    }
    hits.len()
}

// AC-1
#[test]
fn an_explain_stays_with_its_hit_over_a_page_a_depth_a_collapse_and_a_min_score() {
    let node = node();
    let base = |extra: &str| {
        format!(
            r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}],"pagination_depth":5}}}},"explain":true,{extra}}}"#
        )
    };
    for extra in [
        r#""size":10"#,
        r#""size":1,"from":1"#,
        r#""size":10,"collapse":{"field":"tag"}"#,
        r#""size":10,"min_score":0.3"#,
    ] {
        let (s, found) = search(&node, "fuse", &base(extra));
        assert_eq!(s, 200, "{extra}: {found}");
        let n = explanations_belong_to_their_hits(&found);
        assert!(n > 0, "{extra}: {found}");
        assert_eq!(found.matches("_explanation").count(), n, "{extra}: {found}");
    }
}

// AC-1
#[test]
fn an_explain_with_no_page_gives_no_explanation_and_a_missing_one_is_refused_up_front() {
    let node = node();
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{FOX},{BROWN}]}}}},"explain":true,"size":0}}"#
    );
    let (s, none) = search(&node, "fuse", &body);
    assert_eq!(s, 200, "{none}");
    assert!(!none.contains("_explanation"), "{none}");
    // The refusal does not wait for a hit: a sub-query that cannot be
    // explained is refused over a search that matches nothing too.
    let fs = r#"{"function_score":{"boost_mode":"replace","field_value_factor":{"field":"year"},"query":{"match_all":{}}}}"#;
    let nothing = r#"{"term":{"title":"zzzzzz"}}"#;
    let body = format!(r#"{{"query":{{"hybrid":{{"queries":[{nothing},{fs}]}}}},"explain":true}}"#);
    let (s, refused) = search(&node, "fuse", &body);
    assert_eq!(s, 501, "{refused}");
}
