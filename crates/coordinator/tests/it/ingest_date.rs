//! docs/specs/ingest-date: the `date` processor, as `ingest-common` runs it.

use oss_coordinator::ingest::Pipeline;

fn one(processor: &str, source: &str) -> Result<String, String> {
    let p = Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes())
        .expect("compiles");
    p.run(source.as_bytes())
        .map(|b| String::from_utf8(b).expect("utf8"))
}

fn refused(processor: &str) -> String {
    Pipeline::compile(format!(r#"{{"processors":[{processor}]}}"#).as_bytes()).expect_err("refused")
}

fn date(formats: &str, extra: &str) -> String {
    format!(r#"{{"date":{{"field":"d","formats":{formats}{extra}}}}}"#)
}

// AC-1
#[test]
fn date_writes_the_default_output_for_each_kind_of_format() {
    let iso = date(r#"["ISO8601"]"#, "");
    assert_eq!(
        one(&iso, r#"{"d":"2024-01-02T03:04:05.006Z"}"#).unwrap(),
        r#"{"d":"2024-01-02T03:04:05.006Z","@timestamp":"2024-01-02T03:04:05.006Z"}"#
    );
    let unix = date(r#"["UNIX"]"#, r#","target_field":"t""#);
    assert_eq!(
        one(&unix, r#"{"d":1704164645}"#).unwrap(),
        r#"{"d":1704164645,"t":"2024-01-02T03:04:05.000Z"}"#
    );
    let ms = date(r#"["UNIX_MS"]"#, r#","target_field":"t""#);
    assert_eq!(
        one(&ms, r#"{"d":"1704164645006"}"#).unwrap(),
        r#"{"d":"1704164645006","t":"2024-01-02T03:04:05.006Z"}"#
    );
    let pattern = date(r#"["yyyy/MM/dd HH:mm:ss"]"#, r#","target_field":"t""#);
    assert_eq!(
        one(&pattern, r#"{"d":"1969/12/31 23:59:59"}"#).unwrap(),
        r#"{"d":"1969/12/31 23:59:59","t":"1969-12-31T23:59:59.000Z"}"#
    );
}

// AC-2
#[test]
fn date_tries_formats_in_order_and_reports_failures_as_stock_does() {
    let two = date(r#"["yyyy/MM/dd","ISO8601"]"#, r#","target_field":"t""#);
    assert_eq!(
        one(&two, r#"{"d":"2024-01-02"}"#).unwrap(),
        r#"{"d":"2024-01-02","t":"2024-01-02T00:00:00.000Z"}"#
    );
    assert_eq!(
        one(&two, r#"{"d":"nope"}"#).unwrap_err(),
        "unable to parse date [nope]"
    );
    assert_eq!(
        one(&two, "{}").unwrap_err(),
        "field [d] not present as part of path [d]"
    );
}

// AC-3
#[test]
fn date_refuses_what_this_node_does_not_run() {
    for bad in [
        date(r#"["ISO8601"]"#, r#","timezone":"Europe/Paris""#),
        date(r#"["ISO8601"]"#, r#","locale":"fr""#),
        date(r#"["ISO8601"]"#, r#","output_format":"yyyy""#),
        date(r#"["TAI64N"]"#, ""),
        date(r#"["MMM d yyyy"]"#, ""),
        r#"{"date":{"field":"d"}}"#.to_owned(),
        date("[]", ""),
    ] {
        refused(&bad);
    }
    for ok in [
        r#","timezone":"UTC""#,
        r#","locale":"en""#,
        r#","timezone":"+00:00""#,
    ] {
        Pipeline::compile(
            format!(r#"{{"processors":[{}]}}"#, date(r#"["ISO8601"]"#, ok)).as_bytes(),
        )
        .expect("runs");
    }
}
