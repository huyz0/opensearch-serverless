//! A grid aggregation inside a top-level `filter`, `global` or `missing`
//! (docs/specs/geo-grid-in-filter), as a map visualization sends it.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use lucene_analysis::Analyzer;
use oss_testkit::index::Spec;

use crate::OpenShard;
use crate::aggs::bucket::fixed_subs;
use crate::aggs::bucket::query_ranges::QueryRanges;
use crate::aggs::metric::collect::tests::shard_of;
use crate::aggs::metric::write_aggregations;
use crate::aggs::partial::{Value, reduce};
use crate::dsl::parse_chunks;
use crate::search::search;

fn parts(shard: &OpenShard<oss_blob::Emulator>, body: &str) -> Vec<crate::aggs::partial::Partial> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .expect("searches")
        .aggregations
}

fn written(parts: &[crate::aggs::partial::Partial]) -> String {
    let mut out = Vec::new();
    write_aggregations(&mut out, parts).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

const GRID: &str =
    r#""geotile_grid":{"field":"g","precision":3},"aggs":{"c":{"geo_centroid":{"field":"g"}}}"#;

// AC-1
#[test]
fn a_grid_inside_a_filter_holds_the_cells_of_the_filters_documents() {
    // Point `i` is on the equator, `i` half degrees east: tiles of zoom 3 are
    // 45 degrees wide, so the documents 50 to 149 fall in two tiles.
    let shard = shard_of(Spec::new("grid-in-filter", 200).segments_of(50).with_geo());
    let range = r#"{"range":{"n":{"gte":50,"lte":149}}}"#;
    let inside = written(&parts(
        &shard,
        &format!(r#"{{"size":0,"aggs":{{"f":{{"filter":{range},"aggs":{{"m":{{{GRID}}}}}}}}}}}"#),
    ));
    let alone = written(&parts(
        &shard,
        &format!(r#"{{"size":0,"query":{range},"aggs":{{"m":{{{GRID}}}}}}}"#),
    ));
    let cells = alone
        .strip_prefix(r#","aggregations":{"m":"#)
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or_else(|| panic!("a grid: {alone}"));
    assert_eq!(
        inside,
        format!(r#","aggregations":{{"f":{{"doc_count":100,"m":{cells}}}}}"#),
        "{alone}"
    );
    assert!(
        inside.contains(r#""key":"3/4/4","doc_count":40"#),
        "{inside}"
    );
    // A `global` holds every document's cells; a `missing` the query's.
    for (parent, cell) in [
        (r#""global":{}"#, r#""key":"3/6/4","doc_count":20"#),
        (
            r#""missing":{"field":"no_such"}"#,
            r#""key":"3/4/4","doc_count":40"#,
        ),
    ] {
        let got = written(&parts(
            &shard,
            &format!(
                r#"{{"size":0,"query":{range},"aggs":{{"f":{{{parent},"aggs":{{"m":{{{GRID}}}}}}}}}}}"#
            ),
        ));
        assert!(got.contains(cell), "{parent}: {got}");
    }
}

// AC-2
#[test]
fn the_grids_of_two_shards_reduce_cell_for_cell() {
    let shard = shard_of(
        Spec::new("grid-in-filter-reduce", 200)
            .segments_of(50)
            .with_geo(),
    );
    let body = format!(
        r#"{{"size":0,"aggs":{{"f":{{"filter":{{"range":{{"n":{{"lt":100}}}}}},"aggs":{{"m":{{{GRID}}}}}}}}}}}"#
    );
    let one = parts(&shard, &body).remove(0);
    let Some(Value::Filters(both)) = reduce(&[one.value.clone(), one.value.clone()]) else {
        panic!("reduces");
    };
    assert_eq!(both.buckets[0].1, 200);
    let Value::GeoGrid(grid) = &both.subs[0][0] else {
        panic!("a grid: {:?}", both.subs);
    };
    let counts: Vec<u64> = grid.buckets.iter().map(|b| b.1).collect();
    assert_eq!(counts, [180, 20]);
}

// AC-3
#[test]
fn a_grid_under_a_filter_reserves_its_cells_sub_aggregations() {
    let shard = shard_of(
        Spec::new("grid-in-filter-bytes", 200)
            .segments_of(50)
            .with_geo(),
    );
    let reserved = |body: &str| {
        let aggs = parse_chunks([body.as_bytes()]).expect("parses").aggs;
        fixed_subs::reserved(&shard, &aggs, QueryRanges::NONE)
    };
    let with_centroid = reserved(&format!(
        r#"{{"aggs":{{"f":{{"filter":{{"match_all":{{}}}},"aggs":{{"m":{{{GRID}}}}}}}}}}}"#
    ));
    let bare = reserved(
        r#"{"aggs":{"f":{"filter":{"match_all":{}},"aggs":{"m":{"geotile_grid":{"field":"g","precision":3}}}}}}"#,
    );
    // A cell a value of the field: one a document.
    let state = std::mem::size_of::<lucene_aggs::metric_aggs::MetricState>();
    assert!(
        with_centroid >= bare + 200 * state,
        "{with_centroid} {bare}"
    );
}

// AC-4
#[test]
fn a_grid_deeper_than_a_top_level_single_bucket_is_refused() {
    for aggs in [
        format!(
            r#"{{"t":{{"terms":{{"field":"tag"}},"aggs":{{"f":{{"filter":{{"match_all":{{}}}},"aggs":{{"m":{{{GRID}}}}}}}}}}}}}"#
        ),
        format!(
            r#"{{"r":{{"range":{{"field":"n","ranges":[{{"to":5}}]}},"aggs":{{"m":{{{GRID}}}}}}}}}"#
        ),
        format!(
            r#"{{"f":{{"filters":{{"filters":[{{"match_all":{{}}}}]}},"aggs":{{"m":{{{GRID}}}}}}}}}"#
        ),
    ] {
        let body = format!(r#"{{"aggs":{aggs}}}"#);
        let reason = parse_chunks([body.as_bytes()])
            .expect_err("refused")
            .into_failure()
            .reason;
        assert!(
            reason.contains("[geotile_grid] sub-aggregation of a [")
                && reason.ends_with("is not supported by this node yet"),
            "{aggs}: {reason}"
        );
    }
}
