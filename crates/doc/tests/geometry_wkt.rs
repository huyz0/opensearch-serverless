//! docs/specs/field-geo-shape AC-2: a WKT value reads as OpenSearch 3.10.0's
//! `WellKnownText.fromWKT` reads it. Every expected line in
//! `fixtures/geometry/wkt.tsv` was written by the Java itself
//! (`fixtures/geometry/WktFixtures.java` over `libs/geo`), never by this code.

mod geometry_common;

use geometry_common::dump;
use oss_doc::geometry::{self, Options};
use oss_doc::mapping::json::Json;

const FIXTURES: &str = include_str!("fixtures/geometry/wkt.tsv");

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\\u00a0", "\u{a0}")
}

#[test]
fn wkt_reads_as_the_java_reads_it() {
    let mut cases = 0;
    let mut wrong = Vec::new();
    for row in FIXTURES.lines() {
        let mut cols = row.splitn(3, '\t');
        let (Some(flags), Some(wkt), Some(want)) = (cols.next(), cols.next(), cols.next()) else {
            panic!("bad fixture row {row}");
        };
        let (coerce, ignore_z) = match flags {
            "false true" => (false, true),
            "false false" => (false, false),
            "true true" => (true, true),
            "true false" => (true, false),
            other => panic!("bad flags {other}"),
        };
        let options = Options {
            right_orientation: true,
            coerce,
            ignore_z,
        };
        let got = match geometry::parse(&Json::Str(unescape(wkt)), options) {
            Ok(Some(g)) => dump(&g),
            Ok(None) => "null".to_owned(),
            Err(e) => format!("!{}: {}", e.ty, e.reason),
        };
        if got.replace('\n', "\\n") != want {
            wrong.push(format!("{wkt}\n  want {want}\n  got  {got}"));
        }
        cases += 1;
    }
    assert!(cases >= 80, "only {cases} fixture rows");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
