//! docs/specs/node-coordinate: a search over an index's shards on one node.

use std::io;

use oss_reader::dsl::parse_chunks;

use crate::support::{Node, put_shard_copy, put_variant, start};

fn two(index: &str, uuid: &str, name: &str) -> Node {
    let node = start();
    put_variant(&node.store, index, name, |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":2"#)
    });
    put_shard_copy(&node.store, index, uuid, 1);
    node
}

fn run(
    node: &Node,
    index: &str,
    shards: usize,
    body: &str,
    reserve: &(dyn Fn(usize) -> io::Result<()> + Sync),
) -> Result<String, String> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    node.service
        .coordinate(index, shards, &source, 3, reserve)
        .map(|b| String::from_utf8(b).expect("utf-8"))
        .map_err(|e| format!("{e:?}"))
}

fn grant(_: usize) -> io::Result<()> {
    Ok(())
}

#[test]
fn two_shards_answer_as_one_with_each_hit_from_its_shard() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let one = run(
        &node,
        "two",
        1,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect("one shard");
    assert!(
        one.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{one}"
    );
    let both = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect("two shards");
    assert!(
        both.contains(r#""_shards":{"total":2,"successful":2,"skipped":0,"failed":0}"#),
        "{both}"
    );
    assert!(
        both.contains(r#""total":{"value":4,"relation":"eq"}"#),
        "{both}"
    );
    assert_eq!(
        both.matches(r#""_id":"4""#).count(),
        2,
        "one hit from each shard: {both}"
    );
    let paged = run(&node, "two", 2, r#"{"from":4,"size":3}"#, &grant).expect("paged");
    assert_eq!(paged.matches(r#""_id":"#).count(), 3, "{paged}");
}

#[test]
fn the_sort_orders_the_merge() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "sorted");
    let body = run(
        &node,
        "sorted",
        2,
        r#"{"size":100,"sort":[{"year":"desc"},{"_doc":"asc"}]}"#,
        &grant,
    )
    .expect("searches");
    let years: Vec<i64> = body
        .split(r#""sort":["#)
        .skip(1)
        .filter_map(|rest| rest.split([',', ']']).next()?.parse().ok())
        .collect();
    assert!(years.len() >= 4, "{body}");
    assert!(years.windows(2).all(|w| w[0] >= w[1]), "{years:?}");
}

#[test]
fn a_shard_the_index_lacks_fails_alone() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let body = run(&node, "two", 3, r#"{"size":100}"#, &grant).expect("still answers");
    assert!(
        body.contains(r#""total":3,"successful":2,"skipped":0,"failed":1,"failures":[{"shard":2,"index":"two""#),
        "{body}"
    );
    assert_eq!(body.matches(r#""_id":"1""#).count(), 2, "{body}");
}

#[test]
fn a_refused_reserve_fails_the_search() {
    let node = two("compat-term", "compat-term-uuid", "two");
    // The two shards' own reservations go through; the render's is refused.
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let refuse = |_: usize| {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
            return Ok(());
        }
        Err(io::Error::other("the request-body pool is full"))
    };
    let e = run(&node, "two", 2, r#"{"size":10}"#, &refuse).expect_err("refused");
    assert!(e.contains("Fetch"), "{e}");
    assert!(e.contains("the request-body pool is full"), "{e}");
}

#[test]
fn each_shard_reserves_its_own_hits_before_it_searches() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let seen = std::sync::Mutex::new(Vec::new());
    let record = |n: usize| {
        seen.lock().expect("lock").push(n);
        Ok(())
    };
    run(&node, "two", 2, r#"{"size":3}"#, &record).expect("searches");
    let seen = seen.into_inner().expect("lock");
    assert!(seen.len() >= 2, "{seen:?}");
    assert!(seen[..2].iter().all(|n| *n > 0), "{seen:?}");
}

#[test]
fn shards_whose_hits_do_not_fit_fail_before_they_search() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let refuse = |_: usize| Err(io::Error::other("the request-body pool is full"));
    let e = run(&node, "two", 2, r#"{"size":3}"#, &refuse).expect_err("refused");
    assert!(e.contains("AllFailed"), "{e}");
    assert!(e.contains("pool is full"), "{e}");
}

#[test]
fn the_total_follows_track_total_hits() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let off = run(&node, "two", 2, r#"{"track_total_hits":false}"#, &grant).expect("searches");
    assert!(!off.contains(r#""total":{"#), "{off}");
    let capped = run(&node, "two", 2, r#"{"track_total_hits":2}"#, &grant).expect("searches");
    assert!(
        capped.contains(r#""total":{"value":2,"relation":"gte"}"#),
        "{capped}"
    );
}

#[test]
fn the_search_route_answers_an_index_of_two_shards_through_the_coordinator() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let before = crate::support::counts(&node.store);
    let r = crate::support::request(
        node.addr(),
        "POST",
        "/two/_search",
        Some(br#"{"query":{"term":{"title":"brown"}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.text();
    assert!(
        body.contains(r#""_shards":{"total":2,"successful":2,"skipped":0,"failed":0}"#),
        "{body}"
    );
    assert!(
        body.contains(r#""total":{"value":4,"relation":"eq"}"#),
        "{body}"
    );
    let again = crate::support::counts(&node.store);
    let r = crate::support::request(node.addr(), "POST", "/two/_search", Some(b"{}"));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        crate::support::counts(&node.store),
        again,
        "a warm search reads nothing"
    );
    assert!(again.iter().sum::<u64>() > before.iter().sum::<u64>());
}

#[test]
fn a_top_hits_is_merged_across_the_shards_and_its_hits_come_from_them() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "tops");
    let body = run(
        &node,
        "tops",
        2,
        r#"{"size":0,"aggs":{"best":{"top_hits":{"size":3,"sort":[{"year":"desc"},{"_doc":"asc"}]}}}}"#,
        &grant,
    )
    .expect("searches");
    let (_, agg) = body.split_once(r#""aggregations":"#).expect("aggregations");
    assert!(
        agg.starts_with(r#"{"best":{"hits":{"total":{"value":"#),
        "{agg}"
    );
    assert_eq!(agg.matches(r#""_id":"#).count(), 3, "{agg}");
    let years: Vec<i64> = agg
        .split(r#""sort":["#)
        .skip(1)
        .filter_map(|rest| rest.split([',', ']']).next()?.parse().ok())
        .collect();
    assert_eq!(years.len(), 3, "{agg}");
    assert!(years.windows(2).all(|w| w[0] >= w[1]), "{years:?}");
    // The merged best is the best of both shards, so asking one shard for
    // the same window cannot beat it.
    let one = run(
        &node,
        "tops",
        1,
        r#"{"size":0,"aggs":{"best":{"top_hits":{"size":1,"sort":[{"year":"desc"},{"_doc":"asc"}]}}}}"#,
        &grant,
    )
    .expect("one shard");
    let first: i64 = one
        .split(r#""sort":["#)
        .nth(1)
        .and_then(|r| r.split([',', ']']).next()?.parse().ok())
        .expect("a year");
    assert!(years[0] >= first, "{years:?} vs {first}");
}

#[test]
fn a_top_hits_under_a_bucket_is_merged_across_the_shards() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "buckets");
    let body = run(
        &node,
        "buckets",
        2,
        r#"{"size":0,"aggs":{"y":{"terms":{"field":"year","size":100},"aggs":{"best":{"top_hits":{"size":2,"_source":false}}}}}}"#,
        &grant,
    )
    .expect("searches");
    let (_, agg) = body.split_once(r#""aggregations":"#).expect("aggregations");
    let buckets: Vec<&str> = agg.split(r#"{"key":"#).skip(1).collect();
    assert!(!buckets.is_empty(), "{agg}");
    let mut hits = 0;
    for bucket in buckets {
        let count: usize = bucket
            .split(r#""doc_count":"#)
            .nth(1)
            .and_then(|r| r.split([',', '}']).next()?.parse().ok())
            .expect("a count");
        let total: usize = bucket
            .split(r#""hits":{"total":{"value":"#)
            .nth(1)
            .and_then(|r| r.split(',').next()?.parse().ok())
            .expect("a total");
        assert_eq!(total, count, "{bucket}");
        let written = bucket.matches(r#""_id":"#).count();
        assert_eq!(written, count.min(2), "{bucket}");
        hits += written;
    }
    assert!(hits > 0);
}

// docs/specs/sketch-sub-aggs AC-4: each bucket's sketches are merged across
// the shards. Both shards hold the same documents, so a bucket's year has
// one distinct value and is its own median.
#[test]
fn a_cardinality_and_percentiles_under_a_bucket_merge_across_the_shards() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "sketches");
    let body = run(
        &node,
        "sketches",
        2,
        r#"{"size":0,"aggs":{"y":{"terms":{"field":"year","size":100},"aggs":{"c":{"cardinality":{"field":"year"}},"p":{"percentiles":{"field":"year","percents":[50]}}}}}}"#,
        &grant,
    )
    .expect("searches");
    let v: serde_json::Value = serde_json::from_str(&body).expect("json");
    let buckets = v["aggregations"]["y"]["buckets"]
        .as_array()
        .expect("buckets");
    assert!(!buckets.is_empty(), "{body}");
    for bucket in buckets {
        assert_eq!(bucket["c"]["value"].as_u64(), Some(1), "{bucket}");
        assert_eq!(
            bucket["p"]["values"]["50.0"].as_f64(),
            bucket["key"].as_f64(),
            "{bucket}"
        );
        assert_eq!(
            bucket["doc_count"].as_u64().map(|n| n % 2),
            Some(0),
            "{bucket}"
        );
    }
}

// docs/specs/order-by-metric-keys AC-3: a numeric `terms` ordered by a
// percentile across two shards lists its buckets by the reduced value.
#[test]
fn a_terms_ordered_by_a_percentile_ranks_by_the_reduced_value() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "sketches");
    for (order, ascending) in [("p.50", false), ("c", true)] {
        let dir = if ascending { "asc" } else { "desc" };
        let body = run(
            &node,
            "sketches",
            2,
            &format!(
                r#"{{"size":0,"aggs":{{"y":{{"terms":{{"field":"year","size":3,"order":{{"{order}":"{dir}"}}}},"aggs":{{"c":{{"cardinality":{{"field":"year"}}}},"p":{{"percentiles":{{"field":"year","percents":[50]}}}}}}}}}}}}"#
            ),
            &grant,
        )
        .expect("searches");
        let v: serde_json::Value = serde_json::from_str(&body).expect("json");
        let keys: Vec<f64> = v["aggregations"]["y"]["buckets"]
            .as_array()
            .expect("buckets")
            .iter()
            .map(|b| b["key"].as_f64().expect("key"))
            .collect();
        assert_eq!(keys.len(), 3, "{body}");
        // A bucket's median is its year; every cardinality is 1, so ties list by key.
        let mut sorted = keys.clone();
        sorted.sort_by(f64::total_cmp);
        if !ascending {
            sorted.reverse();
        }
        assert_eq!(keys, sorted, "{order}: {body}");
    }
}

// docs/specs/async-search AC-6: a search told to stop gives up before it
// queries a shard, and one that is not told to answers as it always did.
#[test]
fn a_search_told_to_stop_queries_no_shard() {
    use oss_node::sql_route::{SqlBackend, SqlFailure};
    let node = two("compat-term", "compat-term-uuid", "two");
    let names = ["two".to_owned()];
    let body = serde_json::json!({"query": {"term": {"title": "brown"}}});
    let open = node
        .service
        .search_until(&names, &body, &|| false)
        .expect("not told to stop");
    assert!(String::from_utf8_lossy(&open).contains(r#""total":2"#));
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let stop = || {
        asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    };
    match node.service.search_until(&names, &body, &stop) {
        Err(SqlFailure::Body(status, text)) => {
            assert_eq!(status, 400);
            let text = String::from_utf8_lossy(&text);
            assert!(text.contains("task_cancelled_exception"), "{text}");
        }
        other => panic!("expected the cancelled search, got {other:?}"),
    }
    assert!(asked.load(std::sync::atomic::Ordering::SeqCst) >= 1);
}

// docs/specs/keyword-terms-bucket-subs AC-9
#[test]
fn a_terms_split_by_a_date_histogram_answers_over_two_shards() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "splits");
    let body = run(
        &node,
        "splits",
        2,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"tag","size":1,"shard_size":1},"aggs":{"d":{"date_histogram":{"field":"published","calendar_interval":"year"}}}}}}"#,
        &grant,
    )
    .expect("searches");
    // Both shards hold the same five documents: `animal` is three of each.
    assert!(
        body.contains(
            r#""aggregations":{"t":{"doc_count_error_upper_bound":0,"sum_other_doc_count":4,"buckets":[{"key":"animal","doc_count":6,"d":{"buckets":[{"key_as_string":"1999-01-01T00:00:00.000Z","key":915148800000,"doc_count":2},{"key_as_string":"2000-01-01T00:00:00.000Z","key":946684800000,"doc_count":0},{"key_as_string":"2001-01-01T00:00:00.000Z","key":978307200000,"doc_count":2},{"key_as_string":"2002-01-01T00:00:00.000Z","key":1009843200000,"doc_count":2}]}}]}}"#
        ),
        "{body}"
    );
}

#[test]
fn a_weighted_avg_reduces_over_two_shards() {
    let node = two("compat-paging-sort", "compat-paging-sort-uuid", "weighted");
    let body = run(
        &node,
        "weighted",
        2,
        r#"{"size":0,"aggs":{"w":{"weighted_avg":{"value":{"field":"year"},"weight":{"field":"year"}}},"t":{"terms":{"field":"tag","size":1},"aggs":{"w":{"weighted_avg":{"value":{"field":"year"},"weight":{"field":"year"}}}}}}}"#,
        &grant,
    )
    .expect("searches");
    // Both shards hold the same five years: the sum of their squares over
    // their sum, overall and for the three of `animal`.
    assert!(
        body.contains(r#""w":{"value":2002.8070701018573}"#),
        "{body}"
    );
    assert!(
        body.contains(r#"{"key":"animal","doc_count":6,"w":{"value":2000.6674441852715}}"#),
        "{body}"
    );
}

#[test]
fn a_spent_timeout_leaves_out_the_shards_after_the_first_and_says_timed_out() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_timeout(1);
    std::thread::sleep(std::time::Duration::from_millis(10));
    let _held = oss_node::search::stop::install(&control);
    let body = r#"{"query":{"term":{"title":"brown"}}}"#;
    let late = run(&node, "two", 2, body, &grant).expect("answers what it has");
    assert!(late.contains(r#""timed_out":true"#), "{late}");
    // The first shard answered; the second was never asked, and stock counts both as successful.
    assert!(
        late.contains(r#""_shards":{"total":2,"successful":2,"skipped":0,"failed":0}"#),
        "{late}"
    );
    assert!(
        late.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{late}"
    );
}

#[test]
fn a_timeout_not_yet_spent_changes_nothing() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_timeout(600_000);
    let _held = oss_node::search::stop::install(&control);
    let both = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect("two shards");
    assert!(both.contains(r#""timed_out":false"#), "{both}");
    assert!(
        both.contains(r#""total":{"value":4,"relation":"eq"}"#),
        "{both}"
    );
}

#[test]
fn a_cancelled_search_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.cancel();
    let _held = oss_node::search::stop::install(&control);
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect_err("cancelled");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}

#[test]
fn a_search_cancelled_after_its_time_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_cancel_after(1);
    std::thread::sleep(std::time::Duration::from_millis(10));
    let _held = oss_node::search::stop::install(&control);
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect_err("cancelled by its time");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}
