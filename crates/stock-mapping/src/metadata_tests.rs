//! Tests of metadata fields.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json::{self, Json};

use super::*;
use crate::error::Kind;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

fn parse(text: &str) -> Result<Metadata> {
    let Json::Obj(mut m) = json::parse(text.as_bytes()).unwrap() else {
        panic!()
    };
    Metadata::parse(&ctx(), &mut m)
}

fn written(m: &Metadata) -> String {
    let mut out = Out::new();
    out.begin_object();
    m.write(&ctx(), &mut out);
    out.end_object();
    out.finish()
}

#[test]
fn shapes_java_would_break_on_are_refused_by_name() {
    for text in [
        r#"{"_source":{"includes":"a"}}"#,
        r#"{"_source":{"includes":[null]}}"#,
        r#"{"_source":{"fields":{}}}"#,
        r#"{"_routing":{"copy_to":"x"}}"#,
        r#"{"_routing":{"type":5}}"#,
        r#"{"_data_stream_timestamp":{"timestamp_field":"ts"}}"#,
        r#"{"_data_stream_timestamp":{"timestamp_field":{"name":5}}}"#,
    ] {
        assert_eq!(parse(text).unwrap_err().kind, Kind::Unsupported, "{text}");
    }
}

#[test]
fn a_type_names_itself_in_messages_and_defaults_write_nothing() {
    let err = parse(r#"{"_routing":{"type":"x","bogus":1}}"#).unwrap_err();
    assert_eq!(
        err.message,
        "unknown parameter [bogus] on mapper [_routing] of type [x]"
    );
    let m = parse(r#"{"_routing":{"required":false},"_source":{},"other":1}"#).unwrap();
    assert_eq!(written(&m), "{}");
    assert!(!m.routing_required());
    let m = parse(
        r#"{"_data_stream_timestamp":{"enabled":true},"_routing":{"required":true},"_routing ":1}"#,
    )
    .unwrap();
    assert_eq!(
        written(&m),
        r#"{"_data_stream_timestamp":{"enabled":true},"_routing":{"required":true}}"#
    );
    assert!(m.routing_required());
}

#[test]
fn a_field_given_twice_keeps_the_last_and_a_merge_starts_from_the_default() {
    let m = parse(r#"{"_routing":{"required":true},"_routing ":1}"#).unwrap();
    let again = Metadata::parse(
        &ctx(),
        &mut vec![
            (
                "_routing".to_owned(),
                json::parse(br#"{"required":true}"#).unwrap(),
            ),
            (
                "_routing".to_owned(),
                json::parse(br#"{"required":false}"#).unwrap(),
            ),
        ],
    )
    .unwrap();
    assert!(!again.routing_required());
    let err = Metadata::default().merge(&ctx(), &m).unwrap_err();
    assert_eq!(
        err.message,
        "Mapper for [_routing] conflicts with existing mapper:\n\tCannot update parameter [required] from [false] to [true]"
    );
    let ts = parse(r#"{"_data_stream_timestamp":{"timestamp_field":{"name":"ts"}}}"#).unwrap();
    assert_eq!(
        written(&ts),
        r#"{"_data_stream_timestamp":{"timestamp_field":{"name":"ts"}}}"#
    );
}

#[test]
fn a_timestamp_field_prints_as_java_objects_do() {
    // `TimestampField.hashCode` is `31 + name.hashCode()`; "@timestamp"
    // was recorded as 15a570f5.
    assert_eq!(
        timestamp_text(&Val::Str(Some("@timestamp".into()))),
        "org.opensearch.cluster.metadata.DataStream$TimestampField@15a570f5"
    );
}
