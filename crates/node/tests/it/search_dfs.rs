//! docs/specs/search-dfs-one-shard: `search_type=dfs_query_then_fetch` over
//! one shard runs as `query_then_fetch`, as stock does; over several it is
//! refused.

use crate::support::{counts, request, start};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

const TERM: &[u8] = br#"{"query":{"term":{"title":"brown"}}}"#;
const DFS: &str = "search_type=dfs_query_then_fetch";

/// The answer without its `took`, which differs between two runs.
fn untimed(text: &str) -> String {
    let at = text.find(r#""took":"#).expect("took");
    let end = at + text[at..].find(',').expect("comma");
    format!("{}{}", &text[..at], &text[end..])
}

// AC-1
#[test]
fn over_one_shard_dfs_answers_as_query_then_fetch() {
    let node = start();
    let plain = request(node.addr(), "POST", "/compat-term/_search", Some(TERM));
    assert_eq!(plain.status, 200, "{}", plain.text());
    let dfs = request(
        node.addr(),
        "POST",
        &format!("/compat-term/_search?{DFS}"),
        Some(TERM),
    );
    assert_eq!(dfs.status, 200, "{}", dfs.text());
    assert_eq!(untimed(&dfs.text()), untimed(&plain.text()));
}

// AC-2
#[cfg(feature = "coordinator")]
#[test]
fn over_several_shards_dfs_is_refused_and_one_routed_shard_is_served() {
    use oss_cluster::routing::DocumentRouting;
    let node = start();
    put_variant(&node.store, "compat-term", "two", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":2"#)
    });
    put_shard_copy(&node.store, "compat-term", "compat-term-uuid", 1);
    let refused = |path: &str| {
        let r = request(node.addr(), "POST", path, Some(TERM));
        assert_eq!(r.status, 400, "{path}: {}", r.text());
        assert!(
            r.text().contains(
                "the search type [dfs_query_then_fetch] over several shards is not supported by this node yet"
            ),
            "{path}: {}",
            r.text()
        );
    };
    refused(&format!("/two/_search?{DFS}"));
    refused(&format!("/compat-term,two/_search?{DFS}"));
    // Two indexes of one shard each are two shards.
    put_variant(&node.store, "compat-term", "other", |j| j.to_owned());
    refused(&format!("/compat-term,other/_search?{DFS}"));
    // A query beside a suggestion is not a search of only suggestions.
    let mixed = br#"{"query":{"term":{"title":"brown"}},"suggest":{"s":{"text":"quik","term":{"field":"title"}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        &format!("/two/_search?{DFS}"),
        Some(mixed),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    // A search of only suggestions runs as `query_then_fetch` too.
    let suggest = br#"{"suggest":{"s":{"text":"quik","term":{"field":"title"}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        &format!("/two/_search?{DFS}"),
        Some(suggest),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let plain = request(node.addr(), "POST", "/two/_search", Some(suggest));
    assert_eq!(untimed(&r.text()), untimed(&plain.text()));
    // Routed to one shard of the two, it is a search of one shard.
    let routing = DocumentRouting::legacy_scaled(2, 1, 2).expect("layout");
    let to_zero = (0..64)
        .map(|n| format!("r{n}"))
        .find(|r| routing.shard_for(r, Some(r)) == Ok(0))
        .expect("a value for shard 0");
    for narrow in [
        format!("routing={to_zero}"),
        "preference=_shards:0".to_owned(),
    ] {
        let plain = request(
            node.addr(),
            "POST",
            &format!("/two/_search?{narrow}"),
            Some(TERM),
        );
        assert!(
            plain.text().contains(r#""_shards":{"total":1,"#),
            "{}",
            plain.text()
        );
        let dfs = request(
            node.addr(),
            "POST",
            &format!("/two/_search?{narrow}&{DFS}"),
            Some(TERM),
        );
        assert_eq!(dfs.status, 200, "{narrow}: {}", dfs.text());
        assert_eq!(untimed(&dfs.text()), untimed(&plain.text()));
    }
}

// AC-2
#[cfg(feature = "coordinator")]
#[test]
fn a_view_of_several_shards_refuses_dfs_and_one_of_one_serves_it() {
    use oss_blob::{BlobStore, S3Op};
    let body = br#"{"pit":{"id":"AAAAAAAAAAAAAAAAAAAAAA","keep_alive":"10m"},"query":{"term":{"title":"brown"}}}"#;
    // A deadline the keep-alive would move.
    let two = crate::frozen_search::rig(2, 5_000);
    let puts = |rig: &crate::frozen_search::Rig| rig.pits.meter().count(S3Op::Put);
    let before = puts(&two);
    let r = request(
        two.node.addr(),
        "POST",
        &format!("/_search?{DFS}"),
        Some(body),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("over several shards"), "{}", r.text());
    // The refusal leaves the view's deadline as it was.
    assert_eq!(puts(&two), before);
    let one = crate::frozen_search::rig(1, u64::MAX / 2);
    let plain = request(one.node.addr(), "POST", "/_search", Some(body));
    let dfs = request(
        one.node.addr(),
        "POST",
        &format!("/_search?{DFS}"),
        Some(body),
    );
    assert_eq!(dfs.status, 200, "{}", dfs.text());
    assert_eq!(untimed(&dfs.text()), untimed(&plain.text()));
}

// AC-1
#[test]
fn dfs_over_one_shard_makes_the_requests_the_search_without_it_makes() {
    let node = start();
    let path = |extra: &str| format!("/compat-term/_search{extra}");
    // Warm the shard, then compare one search of each.
    let _ = request(node.addr(), "POST", &path(""), Some(TERM));
    let before = counts(&node.store);
    let _ = request(node.addr(), "POST", &path(""), Some(TERM));
    let plain = counts(&node.store);
    let _ = request(node.addr(), "POST", &path(&format!("?{DFS}")), Some(TERM));
    let after = counts(&node.store);
    let spent =
        |a: [u64; 7], b: [u64; 7]| -> Vec<u64> { a.iter().zip(b).map(|(x, y)| y - x).collect() };
    assert_eq!(spent(plain, after), spent(before, plain));
}
