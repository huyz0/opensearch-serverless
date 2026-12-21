//! docs/specs/node-reindex AC-9: `POST /_reindex` with `slices` over a rig
//! of several shards.

// ARITH: offsets into a reply are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::by_query_rig::{Rig, call, put, rig_sliced, shard_of};
use oss_coordinator::docs::by_query::Hit;
use oss_node::by_query::ReindexSettings;

fn reindex_body(extra: &str) -> String {
    format!(
        r#"{{"source":{{"index":"docs","query":{{"match":{{"n":1}}}}}},"dest":{{"index":"dest"{extra}}}}}"#
    )
}

fn dest_of(r: &Rig, id: &str) -> String {
    call(r, "GET", &format!("/dest/_doc/{id}"), None).text()
}

/// A rig of `shards` shards holding `n` source documents, each shard's
/// search seeing its own.
fn sliced_rig(n: usize, shards: u32) -> Rig {
    let r = rig_sliced(ReindexSettings::default(), shards);
    let mut by_shard: std::collections::HashMap<u32, Vec<Hit>> = Default::default();
    for i in 0..n {
        let id = format!("d{i}");
        by_shard
            .entry(shard_of(&id, shards))
            .or_default()
            .push(put(&r, &id));
    }
    *r.matches.by_shard.lock().unwrap() = Some(by_shard);
    *r.matches.page_delay.lock().unwrap() = std::time::Duration::from_millis(150);
    r
}

// docs/specs/node-reindex AC-9
#[test]
fn slices_copy_source_shards_at_once_and_count_them_all() {
    let r = sliced_rig(40, 4);
    let reply = call(&r, "POST", "/_reindex?slices=4", Some(&reindex_body("")));
    let text = reply.text();
    assert_eq!(reply.status, 200, "{text}");
    assert!(
        text.contains(r#""total":40,"updated":0,"created":40"#),
        "{text}"
    );
    for i in 0..40 {
        assert!(
            dest_of(&r, &format!("d{i}")).contains(r#""found":true"#),
            "d{i}"
        );
    }
    let most = r
        .matches
        .most_active
        .load(std::sync::atomic::Ordering::SeqCst);
    assert!(most >= 2, "shards were searched {most} at a time");
    let mut searched = r.matches.searched.lock().unwrap().clone();
    searched.sort_unstable();
    assert_eq!(searched, vec![0, 1, 2, 3], "each shard once");
}

// docs/specs/node-reindex AC-9
#[test]
fn one_slice_and_a_bounded_max_docs_walk_one_shard_at_a_time() {
    let r = sliced_rig(40, 4);
    call(&r, "POST", "/_reindex", Some(&reindex_body("")));
    assert_eq!(
        r.matches
            .most_active
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    let r = sliced_rig(40, 4);
    let reply = call(
        &r,
        "POST",
        "/_reindex?slices=4&max_docs=7",
        Some(&reindex_body("")),
    );
    assert!(reply.text().contains(r#""total":7"#), "{}", reply.text());
    assert_eq!(
        r.matches
            .most_active
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

// docs/specs/node-reindex AC-9
#[test]
fn auto_slices_follow_the_shards_and_the_cap_refuses_more() {
    let r = sliced_rig(8, 4);
    let reply = call(&r, "POST", "/_reindex?slices=auto", Some(&reindex_body("")));
    assert!(reply.text().contains(r#""total":8"#), "{}", reply.text());
    assert!(
        r.matches
            .most_active
            .load(std::sync::atomic::Ordering::SeqCst)
            >= 2
    );
    for bad in ["9", "0", "x", "-1"] {
        let reply = call(
            &r,
            "POST",
            &format!("/_reindex?slices={bad}"),
            Some(&reindex_body("")),
        );
        assert_eq!(reply.status, 400, "slices={bad}: {}", reply.text());
    }
    let reply = call(&r, "POST", "/_reindex?slices=9", Some(&reindex_body("")));
    assert!(reply.text().contains("max_slices"), "{}", reply.text());
}

// docs/specs/node-reindex AC-9
#[test]
fn a_conflict_in_one_slice_aborts_the_reindex() {
    let r = sliced_rig(40, 4);
    call(&r, "PUT", "/dest/_doc/d5", Some(r#"{"n":9}"#));
    let body = reindex_body(r#","op_type":"create""#);
    let reply = call(&r, "POST", "/_reindex?slices=4", Some(&body));
    assert_eq!(reply.status, 409, "{}", reply.text());
    assert!(reply.text().contains("d5"), "{}", reply.text());
}

#[test]
fn rethrottle_wakes_a_paced_walk_before_its_next_page() {
    use super::tasks_route::task_id;
    let r = sliced_rig(40, 4);
    let id = task_id(&call(
        &r,
        "POST",
        "/_reindex?wait_for_completion=false&requests_per_second=1&slices=2",
        Some(&reindex_body("")),
    ));
    let start = std::time::Instant::now();
    loop {
        let reply = call(&r, "GET", &format!("/_tasks/{id}"), None);
        let v: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
        if v["task"]["status"]["throttled_until_millis"]
            .as_u64()
            .unwrap_or_default()
            > 0
        {
            break;
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(5), "{v}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let uri = format!("/_reindex/{id}/_rethrottle?requests_per_second=-1");
    assert_eq!(call(&r, "POST", &uri, None).status, 200);
    let reply = call(
        &r,
        "GET",
        &format!("/_tasks/{id}?wait_for_completion=true&timeout=5s"),
        None,
    );
    let v: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(v["response"]["created"], 40, "{v}");
    assert_eq!(v["response"]["requests_per_second"], -1.0);
}
