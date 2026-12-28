//! What a search reserves for its `has_child` and `has_parent` joins;
//! compiled only under `#[cfg(test)]`.

use oss_testkit::index::Spec;

use super::reserved;
use crate::dsl::parse_chunks;
use crate::search::hits_bytes;

/// A shard of 18 Lucene documents (six blocks of three).
fn shard() -> crate::test_shard::TestShard {
    let spec = Spec::new("jb", 6).segments_of(4).with_nested();
    crate::test_shard::open(&spec)
}

/// The collected bits of 18 ordinals.
const BITS: usize = 3;

fn of(shard: &crate::test_shard::TestShard, body: &str) -> usize {
    reserved(&parse_chunks([body.as_bytes()]).expect("parses"), shard)
}

fn child(extra: &str) -> String {
    format!(r#"{{"has_child":{{"type":"a","query":{{"match_all":{{}}}}{extra}}}}}"#)
}

// docs/specs/join-queries AC-5
#[test]
fn each_join_reserves_its_ordinals_by_score_mode() {
    let shard = shard();
    let q = |q: &str| of(&shard, &format!(r#"{{"query":{q}}}"#));
    assert_eq!(of(&shard, r#"{"size":3}"#), 0);
    assert_eq!(q(r#"{"match_all":{}}"#), 0);
    assert_eq!(q(&child("")), BITS);
    assert_eq!(q(&child(r#","score_mode":"max""#)), BITS + 18 * 8);
    assert_eq!(q(&child(r#","score_mode":"avg""#)), BITS + 18 * 12);
    assert_eq!(q(&child(r#","min_children":2"#)), BITS + 18 * 4);
    assert_eq!(q(&child(r#","max_children":3"#)), BITS + 18 * 4);
    assert_eq!(
        q(r#"{"has_parent":{"parent_type":"p","query":{"match_all":{}},"score":true}}"#),
        BITS + 18 * 8
    );
    // A join inside another join's query, a bool, a constant score, a
    // dis_max, a function score and a nested query each count.
    let inner = child("");
    let nested = format!(
        r#"{{"bool":{{"must":[{inner}],"filter":[{{"constant_score":{{"filter":{inner}}}}}],"should":[{{"dis_max":{{"queries":[{inner}]}}}},{{"function_score":{{"query":{inner}}}}},{{"nested":{{"path":"c","query":{inner}}}}}]}}}}"#
    );
    assert_eq!(q(&nested), 5 * BITS);
    let outer = format!(r#"{{"has_parent":{{"parent_type":"p","query":{inner}}}}}"#);
    assert_eq!(q(&outer), 2 * BITS);
}

// docs/specs/join-queries AC-5
#[test]
fn a_named_join_is_counted_again_and_the_search_reserves_it() {
    let shard = shard();
    let named = child(r#","score_mode":"max","_name":"n""#);
    assert_eq!(
        of(&shard, &format!(r#"{{"query":{named}}}"#)),
        2 * (BITS + 18 * 8)
    );
    // A named join in the post filter is resolved only while it is scored.
    let body = format!(r#"{{"post_filter":{named}}}"#);
    assert_eq!(of(&shard, &body), BITS + 18 * 8);
    let plain = parse_chunks([br#"{"size":3}"#.as_slice()]).expect("parses");
    let joined = format!(
        r#"{{"size":3,"query":{}}}"#,
        child(r#","score_mode":"max""#)
    );
    let joined = parse_chunks([joined.as_bytes()]).expect("parses");
    assert_eq!(
        hits_bytes(&joined, &shard) - hits_bytes(&plain, &shard),
        BITS + 18 * 8
    );
}
