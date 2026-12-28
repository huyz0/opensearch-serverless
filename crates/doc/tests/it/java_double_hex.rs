//! docs/specs/field-geo-shape AC-2: `java_parse_double` reads a hexadecimal
//! floating-point string as `Double.parseDouble` does, bit for bit, on every
//! row of `fixtures/numbers/hex-doubles.tsv`, written by the Java itself
//! (`fixtures/numbers/HexDoubles.java`): rounding ties to even, subnormals,
//! overflow, and the forms it refuses.

use oss_doc::mapping::java_parse_double;

const FIXTURES: &str = include_str!("../fixtures/numbers/hex-doubles.tsv");

#[test]
fn hexadecimal_doubles_parse_as_the_java_parses_them() {
    let mut wrong = Vec::new();
    let mut rows = 0;
    for row in FIXTURES.lines() {
        let (text, want) = row.rsplit_once('\t').expect("a tab");
        let got = java_parse_double(text).map_or("!".to_owned(), |v| format!("{:x}", v.to_bits()));
        if got != want {
            wrong.push(format!("{text:?}: want {want}, got {got}"));
        }
        rows += 1;
    }
    assert!(rows > 300, "only {rows} rows");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
