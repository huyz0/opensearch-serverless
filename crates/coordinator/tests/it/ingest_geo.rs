//! The `ip2geo` ingest processor over a lookup the caller supplies.

use std::cell::RefCell;
use std::net::IpAddr;

use oss_coordinator::ingest::{GeoAnswer, GeoLookup, Pipeline};

/// A lookup that knows `1.2.3.4` and skips `9.9.9.9`, and counts its calls.
struct Fake(RefCell<Vec<String>>);

impl GeoLookup for Fake {
    fn lookup(&self, datasource: &str, addr: IpAddr) -> Result<GeoAnswer, String> {
        self.0.borrow_mut().push(format!("{datasource} {addr}"));
        match addr.to_string().as_str() {
            "1.2.3.4" => Ok(GeoAnswer::Found(vec![
                ("country".to_owned(), "AU".to_owned()),
                ("city".to_owned(), "Brisbane".to_owned()),
            ])),
            "9.9.9.9" => Ok(GeoAnswer::Skipped),
            "5.5.5.5" => Err("datasource [geo] is not available".to_owned()),
            _ => Ok(GeoAnswer::NotFound),
        }
    }
}

fn run(processor: &str, source: &str) -> (Result<String, String>, Vec<String>) {
    let p = Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes())
        .expect("compiles");
    let fake = Fake(RefCell::new(Vec::new()));
    let out = p
        .run_with(source.as_bytes(), &fake)
        .map(|b| String::from_utf8(b).expect("utf8"));
    (out, fake.0.into_inner())
}

const BASIC: &str = r#"{"ip2geo":{"field":"ip","datasource":"geo"}}"#;

#[test]
fn a_found_address_is_annotated_under_ip2geo_by_default() {
    let (out, calls) = run(BASIC, r#"{"ip":"1.2.3.4"}"#);
    assert_eq!(
        out.unwrap(),
        r#"{"ip":"1.2.3.4","ip2geo":{"country":"AU","city":"Brisbane"}}"#
    );
    assert_eq!(calls, vec!["geo 1.2.3.4"]);
}

#[test]
fn target_field_and_properties_choose_what_is_written_and_where() {
    let p = r#"{"ip2geo":{"field":"a.ip","datasource":"geo","target_field":"where","properties":["city","nope"]}}"#;
    let (out, _) = run(p, r#"{"a":{"ip":"1.2.3.4"}}"#);
    assert_eq!(
        out.unwrap(),
        r#"{"a":{"ip":"1.2.3.4"},"where":{"city":"Brisbane"}}"#
    );
}

#[test]
fn an_address_with_no_range_or_beyond_the_bound_is_annotated_with_nothing() {
    assert_eq!(
        run(BASIC, r#"{"ip":"8.8.8.8"}"#).0.unwrap(),
        r#"{"ip":"8.8.8.8"}"#
    );
    assert_eq!(
        run(BASIC, r#"{"ip":"9.9.9.9"}"#).0.unwrap(),
        r#"{"ip":"9.9.9.9"}"#
    );
}

#[test]
fn a_missing_field_or_a_bad_address_fails_unless_ignored() {
    assert_eq!(
        run(BASIC, "{}").0.unwrap_err(),
        "field [ip] not present as part of path [ip]"
    );
    let ignoring = r#"{"ip2geo":{"field":"ip","datasource":"geo","ignore_missing":true}}"#;
    let (out, calls) = run(ignoring, "{}");
    assert_eq!(out.unwrap(), "{}");
    assert!(calls.is_empty(), "nothing looked up");
    assert_eq!(
        run(BASIC, r#"{"ip":"nope"}"#).0.unwrap_err(),
        "'nope' is not an IP string literal."
    );
    assert_eq!(
        run(BASIC, r#"{"ip":5}"#).0.unwrap_err(),
        "field [ip] of type [java.lang.Integer] cannot be cast to [java.lang.String]"
    );
    assert_eq!(
        run(BASIC, r#"{"ip":"5.5.5.5"}"#).0.unwrap_err(),
        "datasource [geo] is not available"
    );
}

#[test]
fn without_a_lookup_the_datasource_does_not_exist() {
    let p = Pipeline::compile(format!(r#"{{"processors":[{BASIC}]}}"#).as_bytes()).unwrap();
    assert_eq!(
        p.run(br#"{"ip":"1.2.3.4"}"#).unwrap_err(),
        "datasource [geo] does not exist"
    );
}

#[test]
fn the_options_are_checked_when_the_pipeline_is_compiled() {
    for bad in [
        r#"{"ip2geo":{"datasource":"geo"}}"#,
        r#"{"ip2geo":{"field":"ip"}}"#,
        r#"{"ip2geo":{"field":"ip","datasource":"geo","what":1}}"#,
        r#"{"ip2geo":{"field":"ip","datasource":"geo","properties":"city"}}"#,
        r#"{"ip2geo":{"field":"ip","datasource":"geo","properties":[1]}}"#,
    ] {
        let def = format!(r#"{{"processors":[{bad}]}}"#);
        assert!(Pipeline::compile(def.as_bytes()).is_err(), "{bad}");
    }
}
