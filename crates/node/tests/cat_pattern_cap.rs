//! docs/specs/node-cluster-routes AC-9: a `_cat/indices` pattern past the
//! match cap is refused rather than cut, and the cap holds for the request.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;

#[test]
fn a_prefix_past_the_pattern_cap_is_refused_rather_than_cut() {
    let r = rig();
    for n in 0..1_001 {
        index(&r, &format!("many-{n:04}"), 1);
    }
    let reply = get(&r, "/_cat/indices/many-*");
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply.text().contains("too_many_indices"),
        "{}",
        reply.text()
    );
}

#[test]
fn the_pattern_cap_holds_for_the_request_not_each_pattern() {
    let r = rig();
    for n in 0..600 {
        index(&r, &format!("a{n:03}"), 1);
        index(&r, &format!("b{n:03}"), 1);
    }
    assert_eq!(get(&r, "/_cat/indices/a*?h=index").status, 200);
    let (reply, asked) = sent(&r, || get(&r, "/_cat/indices/a*,b*?h=index"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(
        reply.text().contains("too_many_indices"),
        "{}",
        reply.text()
    );
    // Refused at the second listing, which reads at most the 400 names left
    // under the cap and one more, before any row is drawn.
    let gets: u64 = asked
        .iter()
        .filter(|(op, _)| *op == S3Op::Get)
        .map(|(_, n)| n)
        .sum();
    assert!(gets <= 401, "{asked:?}");
}
