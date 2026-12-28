//! `resolve` on a `geo_point` field: only counting aggregations read it.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use oss_testkit::index::Spec;

use super::resolve::{Resolved, resolve};
use crate::SharedMapping;
use crate::dsl::parse_chunks;

fn shard() -> crate::test_shard::TestShard {
    let spec = Spec::new("gr", 10).segments_of(10);
    crate::test_shard::open(&spec)
}

fn resolved(agg: &str) -> Result<Resolved, String> {
    resolved_in(
        r#"{"properties":{"loc":{"type":"geo_point"},"tag":{"type":"keyword"}}}"#,
        agg,
    )
}

/// `resolve` of the aggregation `agg` on a shard of `mapping`; the failure's reason.
pub(super) fn resolved_in(mapping: &str, agg: &str) -> Result<Resolved, String> {
    let mut shard = shard();
    shard.meta.mapping = Arc::new(SharedMapping::from_json(mapping).expect("mapping"));
    let body = format!(r#"{{"aggs":{{"a":{agg}}}}}"#);
    let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
    resolve(&aggs[0], &shard).map_err(|e| e.failure.reason)
}

#[test]
fn a_geo_point_is_counted_but_no_other_metric_reads_it() {
    for agg in [
        r#"{"value_count":{"field":"loc"}}"#,
        r#"{"cardinality":{"field":"loc"}}"#,
    ] {
        assert!(matches!(resolved(agg), Ok(Resolved::Numeric(_))), "{agg}");
    }
    assert_eq!(
        resolved(r#"{"sum":{"field":"loc"}}"#).err().as_deref(),
        Some("Field [loc] of type [geo_point] is not supported for aggregation [sum]")
    );
    assert_eq!(
        resolved(r#"{"terms":{"field":"loc"}}"#).err().as_deref(),
        Some("Field [loc] of type [geo_point] is not supported for aggregation [terms]")
    );
}
