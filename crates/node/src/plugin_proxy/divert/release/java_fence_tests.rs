//! Tests of the release's fence and delete against a scripted server.

use super::blocked_in;
use crate::plugin_proxy::divert::release::java_calls::tests::{agent, budget, java, stock};
use crate::plugin_proxy::divert::release::runner::Java;
use oss_doc::mapping::json::parse;

const ACKED: &str = r#"{"acknowledged":true}"#;
const BLOCKED: &str = r#"{"template":{"settings":{"index":{"blocks":{"write":"true"},"number_of_shards":"1"}},"mappings":{},"aliases":{}},"overlapping":[]}"#;
const ID: &str = "oss-release-logs-r1";

#[test]
fn a_fence_is_put_for_the_name_alone_at_the_top_priority_and_checked_to_block() {
    let (origin, served) = stock(vec![(200, ACKED), (200, BLOCKED)]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.fence(ID, ("r1", "U")).expect("fenced");
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("PUT /_index_template/oss-release-logs-r1?create=true HTTP/1.1"),
        "{}",
        seen[0]
    );
    assert!(
        seen[0].ends_with(
            r#"{"index_patterns":["logs"],"priority":9223372036854775807,"template":{"settings":{"index.blocks.write":true}},"_meta":{"release":"r1","uuid":"U"}}"#
        ),
        "{}",
        seen[0]
    );
    assert!(
        seen[1].starts_with("POST /_index_template/_simulate_index/logs HTTP/1.1"),
        "{}",
        seen[1]
    );
}

#[test]
fn a_fence_put_again_is_ours_only_when_its_meta_names_this_release() {
    let ours = r#"{"index_templates":[{"name":"oss-release-logs-r1","index_template":{"_meta":{"release":"r1","uuid":"U"}}}]}"#;
    let other = r#"{"index_templates":[{"name":"oss-release-logs-r1","index_template":{"_meta":{"release":"r0","uuid":"U"}}}]}"#;
    let exists = r#"{"error":{"type":"illegal_argument_exception","reason":"index template [oss-release-logs-r1] already exists"},"status":400}"#;
    let (origin, served) = stock(vec![
        (400, exists),
        (200, ours),
        (200, BLOCKED),
        (400, exists),
        (200, other),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.fence(ID, ("r1", "U")).expect("ours already");
    let refused = java.fence(ID, ("r1", "U")).expect_err("another's");
    assert!(refused.contains("already exists"), "{refused}");
    served.join().expect("served");
}

#[test]
fn a_fence_java_would_not_create_blocked_or_will_not_hold_is_refused() {
    let unblocked = r#"{"template":{"settings":{"index":{"number_of_shards":"1"}}}}"#;
    let (origin, served) = stock(vec![(200, ACKED), (200, unblocked)]);
    let (agent, budget) = (agent(), budget());
    let refused = java(&agent, &origin, &budget, false)
        .fence(ID, ("r1", "U"))
        .expect_err("not blocked");
    assert!(
        refused.contains("without the release's write block"),
        "{refused}"
    );
    served.join().expect("served");
    // Refused, and Java holds no such template: not ours.
    let (origin, served) = stock(vec![(400, "{}"), (404, "{}")]);
    assert!(
        java(&agent, &origin, &budget, false)
            .fence(ID, ("r1", "U"))
            .is_err()
    );
    served.join().expect("served");
}

#[test]
fn simulated_settings_are_read_nested_or_flat() {
    let read = |text: &str| blocked_in(Some(&parse(text.as_bytes()).expect("json")));
    assert!(read(r#"{"index.blocks.write":"true"}"#));
    assert!(read(r#"{"index":{"blocks.write":true}}"#));
    assert!(read(r#"{"index":{"blocks":{"write":"true"}}}"#));
    assert!(!read(r#"{"index":{"blocks":{"write":"false"}}}"#));
    assert!(!read(r#"{}"#));
    assert!(!blocked_in(None));
}

#[test]
fn the_fence_is_removed_and_the_index_deleted_a_missing_one_counting_as_done() {
    let (origin, served) = stock(vec![
        (200, ACKED),
        (404, "{}"),
        (500, "{}"),
        (200, ACKED),
        (404, r#"{"error":{"type":"index_not_found_exception"}}"#),
        (400, "{}"),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.unfence(ID).expect("removed");
    java.unfence(ID).expect("already gone");
    assert!(java.unfence(ID).is_err());
    java.delete().expect("deleted");
    java.delete().expect("already gone");
    assert!(java.delete().is_err());
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("DELETE /_index_template/oss-release-logs-r1 HTTP/1.1"),
        "{}",
        seen[0]
    );
    assert!(
        seen[3].starts_with("DELETE /logs?cluster_manager_timeout=30s HTTP/1.1"),
        "{}",
        seen[3]
    );
}
