//! The geo fixtures against an assembled node: `geo_bounds` and
//! `geo_centroid` answers, and what indexing a `geo_point` accepts and refuses.

use oss_compat::{Body, Fixture, Request, Response};
use serde_json::Value;

use super::{load_dir, replay_geo, root};

/// The steps of the geo aggregation fixture a node serves: the setup, and
/// every `geo_bounds` and `geo_centroid` step but those that use a feature
/// the node refuses as not served yet: `missing` on a bounds or centroid, and a grid.
fn serves_geo_metric(name: &str) -> bool {
    const NOT_YET: [&str; 2] = ["missing value", "of a grid"];
    name.starts_with("create ")
        || name.starts_with("index ")
        || name.starts_with("geo_distance agg")
        || ((name.starts_with("geo_bounds") || name.starts_with("geo_centroid"))
            && !NOT_YET.iter().any(|w| name.contains(w)))
}

#[test]
fn an_assembled_node_answers_the_geo_metric_aggregations_as_stock_opensearch_did() {
    let mut fixtures: Vec<Fixture> = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(p, _)| p.file_name().is_some_and(|n| n == "aggs-geo.json"))
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 1, "the geo aggregation fixture");
    let mut fixture = fixtures.remove(0);
    fixture.steps.retain(|s| serves_geo_metric(&s.name));
    assert!(fixture.steps.len() > 40, "bounds and centroid steps");
    assert!(
        fixture
            .steps
            .iter()
            .filter(|s| s.name.starts_with("geo_distance agg"))
            .count()
            >= 29,
        "the geo_distance steps"
    );
    let failed = replay_geo(fixture, false, false, false, true);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The steps of the geo point values fixture a node does not serve yet or
/// cannot replay: the refusal that quotes a JSON parser's byte offset, the
/// searches that keep only the first hits of an order stock's merges decided,
/// `fields` beside `docvalue_fields`, `_source_includes` on a get, `_mget`,
/// and `_analyze` on a field.
const NOT_REPLAYED: [&str; 10] = [
    "refused: one element array",
    "fields, a pattern",
    "docvalue_fields, a pattern",
    "docvalue_fields, an unmapped field",
    "fields and docvalue_fields together",
    "_source filter",
    "_source excludes",
    "get document 11 with fields filter",
    "mget",
    "analyze is no use on a geo field",
];

fn serves_geo_point_values(name: &str) -> bool {
    !NOT_REPLAYED.contains(&name)
}

#[test]
fn an_assembled_node_indexes_and_refuses_geo_points_as_stock_opensearch_did() {
    let mut fixture = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == "point-values.json"))
        .map(|(_, f)| f)
        .expect("the point values fixture");
    fixture.steps.retain(|s| serves_geo_point_values(&s.name));
    list_recorded_by_id(&mut fixture);
    assert!(fixture.steps.len() > 50, "the index and refusal steps");
    let failed = replay_geo(fixture, false, false, false, true);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Whether `request` is an unsorted search and `body` returns every match:
/// the order of such a list is the order of the segments' documents, which
/// stock's merges decide and a replay cannot repeat.
fn merge_ordered(request: &Request, body: &Value) -> bool {
    let sorted = matches!(&request.body, Body::Json(b) if b.get("sort").is_some());
    let hits = body.pointer("/hits/hits").and_then(Value::as_array);
    let total = body.pointer("/hits/total/value").and_then(Value::as_u64);
    !sorted && hits.is_some_and(|h| h.len() > 1 && Some(h.len() as u64) == total)
}

/// Lists the hits of a merge-ordered answer by `_id`, so a replay compares
/// what each hit holds and not the order stock's merges left.
fn sort_hits(body: &mut Value) {
    if let Some(hits) = body.pointer_mut("/hits/hits").and_then(Value::as_array_mut) {
        hits.sort_by(|a, b| {
            let id = |h: &Value| h["_id"].as_str().unwrap_or_default().parse::<u64>().ok();
            id(a).cmp(&id(b))
        });
    }
}

/// The node's answer to an unsorted search that returns every match, listed
/// by `_id`.
pub(super) fn by_id(request: &Request, response: &mut Response) {
    if let Some(body) = response.body.as_mut()
        && merge_ordered(request, body)
    {
        sort_hits(body);
    }
}

/// The recorded answers to such searches, listed by `_id` as the node's are.
fn list_recorded_by_id(fixture: &mut Fixture) {
    for step in &mut fixture.steps {
        if let Some(response) = step.response.as_mut() {
            by_id(&step.request, response);
        }
    }
}

/// The steps of those indices the node does not serve yet: the grid
/// aggregations, `stored_fields` on a stored `geo_point`, a
/// mapping read of several indices named together, and `inner_hits` `fields`
/// and a `_geo_distance` sort under a nested object.
const NOT_REPLAYED_OPTIONS: [&str; 6] = [
    "geohash_grid",
    "stored_fields",
    "get the created mappings",
    "path: nested fields",
    "path: nested sort",
    "change the type to geo_shape",
];

/// The indices of the geo point options fixture a node serves so far.
const OPTION_INDICES: [&str; 20] = [
    "compat-geo-opt-malformed",
    "compat-geo-opt-z",
    "compat-geo-opt-nullval",
    "compat-geo-opt-invalid",
    "compat-geo-opt-nodv",
    "compat-geo-opt-noindex",
    "compat-geo-opt-stored",
    "compat-geo-opt-multi",
    "compat-geo-opt-multi-boost",
    "compat-geo-opt-multi-bad",
    "compat-geo-opt-multi-bad2",
    "compat-geo-opt-multi-str",
    "compat-geo-opt-multi-an",
    "compat-geo-opt-multi-co",
    "compat-geo-opt-multi-nl",
    "compat-geo-opt-multi-meta",
    "compat-geo-opt-dyn",
    "compat-geo-opt-dyn-tpl",
    "compat-geo-opt-path",
    "compat-geo-opt-put",
];

#[test]
fn an_assembled_node_serves_the_geo_point_options_as_stock_opensearch_did() {
    let mut fixture = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == "point-options.json"))
        .map(|(_, f)| f)
        .expect("the point options fixture");
    fixture.steps.retain(|s| {
        let index = s.request.path.trim_start_matches('/').split('/').next();
        index.is_some_and(|i| i.split(',').all(|n| OPTION_INDICES.contains(&n)))
            && !NOT_REPLAYED_OPTIONS.iter().any(|w| s.name.contains(w))
    });
    list_recorded_by_id(&mut fixture);
    assert!(fixture.steps.len() > 20, "the served indices' steps");
    let failed = replay_geo(fixture, false, false, true, true);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The steps of the geo query fixtures this node does not serve for any
/// query: a negative boost prints the query as `toString` renders it, and
/// `explain`, `_validate` and a failed `_msearch` line are not served.
const NOT_SERVED_QUERIES: [&str; 4] = ["boost negative", "explain", "_validate_query", "msearch"];

/// A geo query or sort fixture, less the steps whose names contain one of
/// `skip`, against an assembled node.
fn replay_file(file: &str, skip: &[&str]) -> Vec<String> {
    let mut fixture = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == file))
        .map(|(_, f)| f)
        .expect("the fixture");
    fixture
        .steps
        .retain(|s| !skip.iter().any(|w| s.name.contains(w)));
    list_recorded_by_id(&mut fixture);
    replay_geo(fixture, false, false, true, true)
}

#[test]
fn an_assembled_node_answers_geo_distance_queries_as_stock_opensearch_did() {
    let failed = replay_file(
        "query-distance.json",
        &[NOT_SERVED_QUERIES.as_slice(), &["distance: a boolean"]].concat(),
    );
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_geo_bounding_box_queries_as_stock_opensearch_did() {
    let failed = replay_file("query-bounding-box.json", &NOT_SERVED_QUERIES);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_geo_polygon_queries_as_stock_opensearch_did() {
    let failed = replay_file("query-polygon.json", &NOT_SERVED_QUERIES);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The steps of the sort fixture a node does not serve: a nested sort, a plane
/// distance (whose values differ from stock's by a few metres), a query on
/// `_id`, `script_fields` and a script sort, a `function_score` decay, and the
/// `max_score` of a sort that starts with `_score`.
const NOT_SERVED_SORTS: [&str; 7] = [
    "plane",
    "missing documents",
    "script",
    "function_score",
    "a nested path without a nested field",
    "a nested filter without a path",
    "_score then distance",
];

#[test]
fn an_assembled_node_answers_geo_distance_sorts_as_stock_opensearch_did() {
    let mut skip = NOT_SERVED_QUERIES.to_vec();
    skip.extend(NOT_SERVED_SORTS);
    let failed = replay_file("sort-geo-distance.json", &skip);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The steps of the aggregation fixture that set the index up.
const AGGS_SETUP: [&str; 2] = ["create compat-geo-aggs", "index the cities"];

/// The geohash grid steps a node does not serve yet: a precision given as a
/// distance, a `geo_bounds` under a bucket, a grid under a `terms`, and
/// aggregation `meta`.
const NOT_REPLAYED_GEOHASH: [&str; 4] = [
    "geohash_grid precision as a distance",
    "geohash_grid with a bounds sub-aggregation",
    "geohash_grid under terms",
    "geohash_grid with meta",
];

#[test]
fn an_assembled_node_serves_the_geohash_grid_as_stock_opensearch_did() {
    let mut fixture = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == "aggs-geo.json"))
        .map(|(_, f)| f)
        .expect("the aggregation fixture");
    fixture.steps.retain(|s| {
        AGGS_SETUP.contains(&s.name.as_str())
            || (s.name.starts_with("geohash_grid")
                && !NOT_REPLAYED_GEOHASH.contains(&s.name.as_str()))
    });
    list_recorded_by_id(&mut fixture);
    assert!(fixture.steps.len() > 40, "the setup and the geohash steps");
    let failed = replay_geo(fixture, false, false, false, true);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The geotile and geohex grid steps a node does not serve yet: a `geo_bounds`
/// under a bucket and a grid under a `terms`, as for the geohash grid.
const NOT_REPLAYED_TILE_HEX: [&str; 4] = [
    "geotile_grid with a bounds sub-aggregation",
    "geotile_grid under terms",
    "geohex_grid with a bounds sub-aggregation",
    "geohex_grid under terms",
];

fn replay_grid_steps(prefix: &str) {
    let mut fixture = load_dir(&root().join("compat/geo"))
        .expect("fixtures load")
        .into_iter()
        .find(|(p, _)| p.file_name().is_some_and(|n| n == "aggs-geo.json"))
        .map(|(_, f)| f)
        .expect("the aggregation fixture");
    fixture.steps.retain(|s| {
        AGGS_SETUP.contains(&s.name.as_str())
            || (s.name.starts_with(prefix) && !NOT_REPLAYED_TILE_HEX.contains(&s.name.as_str()))
    });
    list_recorded_by_id(&mut fixture);
    assert!(fixture.steps.len() > 40, "the setup and the {prefix} steps");
    let failed = replay_geo(fixture, false, false, false, true);
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_serves_the_geotile_grid_as_stock_opensearch_did() {
    replay_grid_steps("geotile_grid");
}

#[test]
fn an_assembled_node_serves_the_geohex_grid_as_stock_opensearch_did() {
    replay_grid_steps("geohex_grid");
}
