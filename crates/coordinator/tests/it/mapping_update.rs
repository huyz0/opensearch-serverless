//! docs/specs/coordinator-mapping-update: a mapping update is planned the way
//! the shell merges it.

use oss_coordinator::indices::mapping_update::{
    ATTEMPTS, MappingPlan, plan, plan_with_reservation, status_of,
};

#[test]
fn native_ann_does_not_change_the_mapping_used_by_accepted_wal_records() {
    let stored = r#"{"dynamic":false,"properties":{"v":{"type":"knn_vector","dimension":2,"method":{"engine":"extended","name":"ivf"}}}}"#;
    let update = br#"{"properties":{"formerly_ignored":{"type":"long"}}}"#;
    let options = oss_doc::mapping::ParseOptions {
        knn: Some(true),
        ..oss_doc::mapping::ParseOptions::default()
    };
    let merge = |mapping, body: &[u8]| {
        plan_with_reservation(Some(mapping), Some(body), options, &mut |_| Ok(()))
    };
    let refused = merge(stored, update).expect_err("an update could expand an accepted WAL record");
    assert_eq!(refused.status, 400);
    assert!(refused.reason.contains("reindex"), "{}", refused.reason);
    assert_eq!(merge(stored, b"{}").unwrap(), MappingPlan::Unchanged);
    assert!(matches!(
        merge(r#"{"dynamic":false}"#, update).unwrap(),
        MappingPlan::Replace(_)
    ));
}
use oss_doc::mapping::{MappingError, ParseOptions};

const A: &str = r#"{"properties":{"a":{"type":"keyword"}}}"#;

fn refused(current: Option<&str>, body: &str) -> (u16, &'static str, String) {
    let r = plan(current, Some(body.as_bytes())).expect_err("refused");
    (r.status, r.kind, r.reason)
}

#[test]
fn a_body_is_required() {
    for body in [None, Some(&b""[..])] {
        let r = plan(Some(A), body).unwrap_err();
        assert_eq!(
            (r.status, r.kind, r.reason.as_str()),
            (400, "missing_body", "a mapping body is required")
        );
    }
}

#[test]
fn a_body_is_merged_over_the_stored_mapping() {
    let merged = r#"{"properties":{"a":{"type":"keyword"},"b":{"type":"long"}}}"#;
    for body in [
        r#"{"properties":{"b":{"type":"long"}}}"#,
        r#"{"_doc":{"properties":{"b":{"type":"long"}}}}"#,
    ] {
        assert_eq!(
            plan(Some(A), Some(body.as_bytes())),
            Ok(MappingPlan::Replace(merged.to_owned())),
            "{body}"
        );
    }
}

#[test]
fn a_change_that_changes_nothing_is_unchanged() {
    assert_eq!(
        plan(Some(A), Some(A.as_bytes())),
        Ok(MappingPlan::Unchanged)
    );
    assert_eq!(
        plan(Some(A), Some(br#"{"properties":{}}"#)),
        Ok(MappingPlan::Unchanged)
    );
    // With nothing stored, the first mapping is always written.
    assert_eq!(
        plan(None, Some(A.as_bytes())),
        Ok(MappingPlan::Replace(A.to_owned()))
    );
    assert_eq!(
        plan(None, Some(br#"{"properties":{}}"#)),
        Ok(MappingPlan::Replace("{}".to_owned()))
    );
}

#[test]
fn refusals_keep_their_type_and_message_with_their_status() {
    assert_eq!(
        refused(Some(A), r#"{"properties":{"a":{"type":"long"}}}"#),
        (
            400,
            "illegal_argument_exception",
            "mapper [a] cannot be changed from type [keyword] to [long]".to_owned()
        )
    );
    let (status, kind, reason) = refused(Some(A), "{");
    assert_eq!((status, kind), (400, "mapper_parsing_exception"));
    assert!(
        reason.starts_with("Failed to parse mapping [_doc]: "),
        "{reason}"
    );
    // A stored mapping that does not parse is refused the same way.
    let (status, kind, _) = refused(Some("{"), A);
    assert_eq!((status, kind), (400, "mapper_parsing_exception"));
    assert_eq!(status_of("mapper_exception"), 500);
    assert_eq!(status_of("unsupported_mapping"), 501);
    assert_eq!(status_of("illegal_argument_exception"), 400);
    assert_eq!(status_of("mapper_parsing_exception"), 400);
}

#[test]
fn the_swap_is_tried_four_times() {
    assert_eq!(ATTEMPTS, 4);
}

#[test]
fn a_valid_legacy_template_echo_denied_comparison_memory_is_a_retryable_refusal() {
    let stored = r#"{"dynamic_templates":[{"v":{"match":"v*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#;
    let reordered = br#"{"dynamic_templates":[{"v":{"mapping":{"method":{"name":"hnsw","engine":"faiss"},"dimension":3,"type":"knn_vector"},"match":"v*"}}]}"#;
    let mut charged = 0;
    let refused = plan_with_reservation(
        Some(stored),
        Some(reordered),
        ParseOptions::STORED,
        &mut |bytes| {
            charged = bytes;
            Err(MappingError::of_kind(
                "circuit_breaking_exception",
                "comparison memory unavailable",
            ))
        },
    )
    .unwrap_err();
    assert!(charged > 0);
    assert_eq!(
        (refused.status, refused.kind, refused.reason.as_str()),
        (
            429,
            "circuit_breaking_exception",
            "comparison memory unavailable"
        )
    );
    let allowed = plan_with_reservation(
        Some(stored),
        Some(reordered),
        ParseOptions::STORED,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert!(
        matches!(allowed, MappingPlan::Replace(_)),
        "the same request is valid when admitted"
    );
}
