//! The commit manifest's `field_bounds.geo`: the box of a geo field.

use oss_format::{
    CommitManifest, FieldBounds, GeoBound, GeoRange, MAX_GEO_BYTES, MAX_GEO_FIELDS, PruningDigest,
    encode_manifest_with_digest,
};

fn geo(name: &str, lat: (i32, i32), lon: (i32, i32)) -> GeoBound {
    GeoBound {
        name: name.to_owned(),
        range: GeoRange { lat, lon },
    }
}

fn encode(digest: &PruningDigest) -> Vec<u8> {
    encode_manifest_with_digest(1, None, &[], -1, -1, Some(digest)).unwrap()
}

#[test]
fn a_geo_box_round_trips_and_a_geo_only_commit_is_written() {
    let bounds = FieldBounds::default().with_geo(vec![
        geo("work", (-5, 7), (-9, 9)),
        geo("home", (i32::MIN, 3), (4, i32::MAX)),
    ]);
    let digest = PruningDigest::default().with_bounds(bounds);
    let bytes = encode(&digest);
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(
        text.contains(r#""geo":{"home":[-2147483648,3,4,2147483647],"work":[-5,7,-9,9]}"#),
        "{text}"
    );
    let parsed = CommitManifest::parse(&bytes).unwrap().digest.unwrap();
    assert_eq!(parsed, digest);
    assert_eq!(
        parsed.bounds().geo_bound("work").unwrap().range.lon,
        (-9, 9)
    );
}

#[test]
fn a_manifest_without_geo_is_written_as_before() {
    let digest =
        PruningDigest::default().with_bounds(FieldBounds::new(vec![], vec!["a".to_owned()]));
    let text = String::from_utf8(encode(&digest)).unwrap();
    assert!(!text.contains("geo"), "{text}");
}

#[test]
fn malformed_and_inverted_geo_entries_parse_without_the_field() {
    let good = encode(
        &PruningDigest::default().with_bounds(FieldBounds::default().with_geo(vec![geo(
            "ok",
            (1, 2),
            (3, 4),
        )])),
    );
    let text = String::from_utf8(good).unwrap().replace(
        r#""ok":[1,2,3,4]"#,
        r#""ok":[1,2,3,4],"inv":[5,1,0,9],"short":[1,2,3],"long":[1,2,3,4,5],"big":[1,2,3,99999999999],"word":["a",2,3,4],"obj":{"x":1}"#,
    );
    let parsed = CommitManifest::parse(text.as_bytes())
        .unwrap()
        .digest
        .unwrap();
    let names: Vec<&str> = parsed
        .bounds()
        .geo()
        .iter()
        .map(|g| g.name.as_str())
        .collect();
    assert_eq!(names, ["ok"]);
}

#[test]
fn union_keeps_only_fields_both_bound_over_the_union_of_their_boxes() {
    let a =
        FieldBounds::default().with_geo(vec![geo("p", (0, 5), (0, 5)), geo("q", (0, 1), (0, 1))]);
    let b = FieldBounds::default().with_geo(vec![geo("p", (-3, 2), (4, 8))]);
    let u = a.union(&b);
    assert_eq!(u.geo().len(), 1);
    assert_eq!(
        u.geo_bound("p").unwrap().range,
        GeoRange {
            lat: (-3, 5),
            lon: (0, 8)
        }
    );
}

#[test]
fn eight_geo_fields_stay_inside_the_budget_and_more_are_dropped_whole() {
    let many: Vec<GeoBound> = (0..12)
        .map(|i| {
            geo(
                &format!("f{i:02}"),
                (i32::MIN, i32::MAX),
                (i32::MIN, i32::MAX),
            )
        })
        .collect();
    let bounds = FieldBounds::default().with_geo(many);
    assert_eq!(bounds.geo().len(), MAX_GEO_FIELDS);
    let mut out = Vec::new();
    bounds.write_json(&mut out);
    let text = String::from_utf8(out).unwrap();
    let geo_part = &text[text.find(r#""geo""#).unwrap()..];
    assert!(geo_part.len() <= MAX_GEO_BYTES, "{} bytes", geo_part.len());
    let long = FieldBounds::default().with_geo(vec![geo(&"n".repeat(2000), (0, 1), (0, 1))]);
    assert!(long.geo().is_empty());
}

#[test]
fn eight_geo_fields_with_twelve_byte_names_add_a_measured_number_of_bytes() {
    let plain =
        PruningDigest::default().with_bounds(FieldBounds::new(vec![], vec!["a".to_owned()]));
    let geo: Vec<GeoBound> = (0..8)
        .map(|i| {
            geo(
                &format!("location_{i:03}"),
                (-1_000_000_000, 1_000_000_000),
                (-2_000_000_000, 2_000_000_000),
            )
        })
        .collect();
    let with = PruningDigest::default()
        .with_bounds(FieldBounds::new(vec![], vec!["a".to_owned()]).with_geo(geo));
    let grown = encode(&with).len() - encode(&plain).len();
    assert_eq!(grown, MEASURED, "grew by {grown} bytes");
    assert!(grown <= MAX_GEO_BYTES);
}

const MEASURED: usize = 512;
