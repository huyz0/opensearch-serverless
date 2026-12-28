//! The keys of a `terms` over a script with string keys.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::{MAX_KEY_BYTES, MAX_KEYS, MAX_KEYS_WITH_SUBS, ScriptKeys};

#[test]
fn a_key_keeps_its_id_and_the_keys_stop_at_their_bound() {
    let keys = ScriptKeys::default();
    let a = keys.id("a".to_owned()).expect("an id");
    let b = keys.id("b".to_owned()).expect("an id");
    assert_ne!(a, b);
    assert_eq!(keys.id("a".to_owned()).ok(), Some(a));
    assert_eq!(keys.key(b).as_deref(), Some("b"));
    assert_eq!(keys.key(-1), None);
    assert_eq!(keys.key(99), None);
    // A key that would pass the bound gets no id; one already known still does.
    assert!(keys.id("x".repeat(MAX_KEY_BYTES)).is_err());
    assert_eq!(keys.id("a".to_owned()).ok(), Some(a));
    assert_eq!(keys, ScriptKeys::default());
    assert_eq!(format!("{keys:?}"), "ScriptKeys");
}

#[test]
fn the_keys_reach_their_byte_and_count_bounds_exactly() {
    let keys = ScriptKeys::default();
    assert!(keys.id("x".repeat(MAX_KEY_BYTES - 1)).is_ok());
    assert!(keys.id("y".to_owned()).is_ok());
    let over = keys.id("z".to_owned()).expect_err("over");
    assert!(over.to_string().contains("bytes"), "{over}");
    let keys = ScriptKeys::default();
    for i in 0..MAX_KEYS {
        assert!(keys.id(i.to_string()).is_ok(), "{i}");
    }
    let over = keys.id("over".to_owned()).expect_err("over");
    assert!(
        matches!(over, lucene_search::Error::TooManyBuckets(made, limit) if made == MAX_KEYS + 1 && limit == MAX_KEYS),
        "{over}"
    );
    assert_eq!(keys.id("0".to_owned()).ok(), Some(0));
}

#[test]
fn each_search_gets_fresh_keys_and_a_request_without_them_is_borrowed() {
    use std::sync::Arc;

    use crate::aggs::metric::{Metric, MetricAgg};

    let plain = [MetricAgg::new("n", Metric::Max, "n")];
    assert!(matches!(
        super::fresh(&plain),
        std::borrow::Cow::Borrowed(_)
    ));
    let shared = Arc::new(ScriptKeys::default());
    shared.id("a".to_owned()).expect("an id");
    let mut sub = MetricAgg::new("t", Metric::Terms, "");
    sub.script_keys = Some(Arc::clone(&shared));
    let mut parent = MetricAgg::new("p", Metric::Filter, "");
    parent.subs = vec![sub];
    let fresh = super::fresh(std::slice::from_ref(&parent));
    let keys = fresh[0].subs[0].script_keys.as_ref().expect("keys");
    assert!(!Arc::ptr_eq(keys, &shared));
    assert_eq!(keys.key(0), None);
    // With sub-aggregations, fewer keys, and less reserved.
    let mut with_subs = fresh[0].subs[0].clone();
    assert_eq!(super::max_keys(&with_subs), MAX_KEYS);
    let plain_bytes = super::state_bytes(&with_subs);
    with_subs.subs = vec![MetricAgg::new("m", Metric::Max, "n")];
    assert_eq!(super::max_keys(&with_subs), MAX_KEYS_WITH_SUBS);
    assert!(super::state_bytes(&with_subs) < plain_bytes);
    let keys = &super::fresh(std::slice::from_ref(&with_subs))[0];
    let keys = keys.script_keys.as_ref().expect("keys");
    for i in 0..MAX_KEYS_WITH_SUBS {
        assert!(keys.id(i.to_string()).is_ok(), "{i}");
    }
    assert!(keys.id("over".to_owned()).is_err());
}
