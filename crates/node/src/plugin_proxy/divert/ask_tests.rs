//! Reading Java's answer to whether it holds a name.

use super::default_pipeline;
use crate::plugin_proxy::divert::holds::Says;

#[test]
fn an_index_with_a_default_pipeline_reroutes_and_none_holds() {
    assert_eq!(
        default_pipeline(br#"{"logs":{"settings":{}}}"#),
        Says::Holds,
        "no default pipeline set"
    );
    assert_eq!(
        default_pipeline(br#"{"logs":{"settings":{"index.default_pipeline":"_none"}}}"#),
        Says::Holds,
        "_none is no pipeline"
    );
    assert_eq!(
        default_pipeline(
            br#"{"a":{"settings":{}},"b":{"settings":{"index.default_pipeline":"by-date"}}}"#
        ),
        Says::Reroutes("by-date".into()),
        "one index of an alias or data stream is enough"
    );
}

#[test]
fn an_answer_that_cannot_be_read_rules_nothing_out() {
    for body in [
        &b""[..],
        b"[]",
        b"{\"logs\":{}}",
        b"{\"logs\":{\"settings\":{\"index.default_pipeline\":1}}}",
        b"{\"logs\":",
    ] {
        assert_eq!(default_pipeline(body), Says::Unsure, "{body:?}");
    }
}
