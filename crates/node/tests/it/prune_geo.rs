//! docs/specs/prune-geo-bounds AC-4: a geo filter outside a commit's box
//! skips its shards through a node.

use oss_blob::{Emulator, Rounds};

use crate::prune::{QUIET, answer, node_bounded, shards};
use crate::support::loaded;

/// Encoded degrees, from the definition: `floor(degrees / (range / 2^32))`.
fn encoded(degrees: f64, range: f64) -> i64 {
    (degrees / (range / 4_294_967_296.0)).floor() as i64
}

/// docs/specs/prune-geo-bounds AC-4: a `geo_bounding_box` or `geo_distance`
/// filter wholly outside a commit's `loc` box skips its shards with the
/// answers of the switch-off search; one reaching the box skips none.
#[test]
fn a_geo_filter_outside_the_commit_box_skips_shards_through_a_node() {
    let geo = format!(
        r#""field_bounds":{{"keywords":{{}},"absent":[],"geo":{{"loc":[{},{},{},{}]}}}}"#,
        encoded(10.0, 180.0),
        encoded(20.0, 180.0),
        encoded(30.0, 360.0),
        encoded(40.0, 360.0),
    );
    let make = |on| {
        node_bounded(
            3,
            on,
            |_| QUIET,
            loaded(Rounds::new(Emulator::new(64 << 20, 1))),
            Some(&geo),
        )
    };
    let (on, off) = (make(true), make(false));
    let bbox = |top: f64, left: f64, bottom: f64, right: f64| {
        format!(
            r#"{{"query":{{"geo_bounding_box":{{"loc":{{"top_left":{{"lat":{top},"lon":{left}}},"bottom_right":{{"lat":{bottom},"lon":{right}}}}}}}}}}}"#
        )
    };
    let distance = |km: u32, lat: f64, lon: f64| {
        format!(
            r#"{{"query":{{"geo_distance":{{"distance":"{km}km","loc":{{"lat":{lat},"lon":{lon}}}}}}}}}"#
        )
    };
    for body in [bbox(60.0, 30.0, 50.0, 40.0), distance(10, 50.0, 35.0)] {
        let (pruned, _) = on.search(&body);
        assert!(
            shards(&pruned).contains(r#""skipped":2"#),
            "{body}: {pruned}"
        );
        assert_eq!(answer(&pruned), answer(&off.search(&body).0), "{body}");
    }
    for body in [bbox(25.0, 35.0, 15.0, 45.0), distance(10, 15.0, 35.0)] {
        // Fresh nodes, so neither has opened a shard for an earlier search.
        let (kept, on_requests) = make(true).search(&body);
        let (expected, off_requests) = make(false).search(&body);
        assert!(shards(&kept).contains(r#""skipped":0"#), "{body}: {kept}");
        assert_eq!(answer(&kept), answer(&expected), "{body}");
        assert_eq!(on_requests, off_requests, "{body}");
    }
}
