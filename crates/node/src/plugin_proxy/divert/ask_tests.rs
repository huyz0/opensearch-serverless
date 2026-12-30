//! Reading Java's answer to whether it holds a name, in the shapes Java
//! 3.10 answers `GET /<name>/_settings/index.default_pipeline` with
//! `include_defaults=true`.

use super::default_pipeline;
use crate::plugin_proxy::divert::holds::Says;

#[test]
fn an_index_with_a_default_pipeline_reroutes_and_none_holds() {
    assert_eq!(
        default_pipeline(
            br#"{"plain":{"settings":{},"defaults":{"index.default_pipeline":"_none"}}}"#
        ),
        Says::Holds,
        "no default pipeline set"
    );
    assert_eq!(
        default_pipeline(
            br#"{"none":{"settings":{"index.default_pipeline":"_none"},"defaults":{}}}"#
        ),
        Says::Holds,
        "_none set is no pipeline"
    );
    assert_eq!(
        default_pipeline(
            br#"{"a":{"settings":{},"defaults":{"index.default_pipeline":"_none"}},
                 ".ds-logs-000001":{"settings":{"index.default_pipeline":"by-date"},"defaults":{}}}"#
        ),
        Says::Reroutes("by-date".into()),
        "one index of an alias or a data stream's backing index is enough"
    );
}

#[test]
fn an_answer_that_cannot_rule_a_pipeline_out_is_unsure() {
    for body in [
        &b""[..],
        b"[]",
        b"{}",
        b"{\"logs\":{}}",
        b"{\"logs\":{\"settings\":{}}}",
        b"{\"logs\":{\"settings\":{\"index.default_pipeline\":1}}}",
        b"{\"logs\":",
    ] {
        assert_eq!(
            default_pipeline(body),
            Says::Unsure,
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}
