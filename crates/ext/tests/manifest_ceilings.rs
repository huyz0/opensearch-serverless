//! A route's declared ceilings (docs/specs/plugin-route-ceilings AC-1, AC-2).

use oss_ext::manifest::{Manifest, ManifestError};

const GOOD: &str = r#"{"plugin":{"id":"geo","version":"1.2.0","api":"1.0"},
"points":[{"name":"rest","version":1}],
"routes":[{"method":"GET","path":"/_plugins/geo/{place}","action":"read"}]}"#;

fn parse(text: &str) -> Result<Manifest, ManifestError> {
    Manifest::parse(text.as_bytes())
}

fn key_of(text: &str) -> String {
    match parse(text).expect_err("refused") {
        ManifestError::Invalid(e) => e.key().to_owned(),
        other => panic!("not a structural refusal: {other:?}"),
    }
}

// docs/specs/plugin-route-ceilings AC-1
#[test]
fn a_route_may_declare_ceilings_within_the_points() {
    let text = GOOD.replace(
        r#""action":"read"}"#,
        r#""action":"read","max_in":4096,"max_out":65536}"#,
    );
    let m = parse(&text).expect("parses");
    assert_eq!(m.routes()[0].max_in(), Some(4096));
    assert_eq!(m.routes()[0].max_out(), Some(65536));
    let plain = parse(GOOD).expect("parses");
    assert_eq!(plain.routes()[0].max_in(), None);
    assert_eq!(plain.routes()[0].max_out(), None);
    let top = oss_ext::point("rest").expect("rest");
    let at = GOOD.replace(
        r#""action":"read"}"#,
        &format!(
            r#""action":"read","max_in":{},"max_out":{}}}"#,
            top.max_in, top.max_out
        ),
    );
    assert!(parse(&at).is_ok(), "the point's own ceiling is allowed");
}

// docs/specs/plugin-route-ceilings AC-2
#[test]
fn a_route_ceiling_that_is_not_a_bound_is_refused_naming_it() {
    let top = oss_ext::point("rest").expect("rest");
    for (key, bad) in [
        ("max_in", "0".to_owned()),
        ("max_out", "0".to_owned()),
        ("max_in", (u64::from(top.max_in) + 1).to_string()),
        ("max_out", (u64::from(top.max_out) + 1).to_string()),
        ("max_in", "1.5".to_owned()),
        ("max_out", "\"big\"".to_owned()),
        ("max_in", "-1".to_owned()),
    ] {
        let text = GOOD.replace(
            r#""action":"read"}"#,
            &format!(r#""action":"read","{key}":{bad}}}"#),
        );
        assert_eq!(key_of(&text), format!("routes[0].{key}"), "{key}={bad}");
    }
    let twice = GOOD.replace(
        r#""action":"read"}"#,
        r#""action":"read","max_in":1,"max_in":2}"#,
    );
    assert!(parse(&twice).is_err());
}
