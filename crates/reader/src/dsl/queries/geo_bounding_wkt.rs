//! The WKT form of a `geo_bounding_box`'s box.

/// `GeoWKTParser.parseBoundingBox`'s refusal of a text that is a geometry but
/// not a bounding box: it names the geometry it found.
pub(super) fn refusal(text: &str) -> String {
    // ALLOC: error path; one word of the body.
    let word: String = text
        .trim()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        // ALLOC: error path; one word of the body.
        .collect();
    // ALLOC: error path; one word of the body.
    let name = word.to_uppercase();
    let known = [
        "POINT",
        "LINESTRING",
        "POLYGON",
        "MULTIPOINT",
        "MULTILINESTRING",
    ];
    if known.contains(&name.as_str()) || name == "MULTIPOLYGON" || name == "GEOMETRYCOLLECTION" {
        // ALLOC: error path; one message.
        return format!("failed to parse WKT bounding box. [{name}] found. expected [ENVELOPE]");
    }
    "failed to parse WKT bounding box".to_owned()
}

/// The four numbers of WKT `BBOX (minLon, maxLon, maxLat, minLat)`.
pub(super) fn envelope(text: &str) -> Option<[f64; 4]> {
    let rest = text.trim();
    let rest = rest
        .get(..4)
        .filter(|h| h.eq_ignore_ascii_case("bbox"))
        .and_then(|_| rest.get(4..))?
        .trim();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    let mut numbers = inner
        .split(',')
        .map(|n| oss_doc::mapping::java_parse_double(n.trim()));
    let found = [
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
    ];
    numbers.next().is_none().then_some(found)
}
