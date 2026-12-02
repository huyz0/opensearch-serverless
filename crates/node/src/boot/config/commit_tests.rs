//! The commit staging variables.
use super::super::tests::{FS, lookup, with};
use super::super::*;

#[test]
fn commit_staging_is_on_by_default_and_set_by_its_two_variables() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert_eq!(on.commit_checkpoint_millis, Some(60_000));
    let off = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_COMMIT_STAGING", "false"),
        ("OSS_COMMIT_LOGGED", "false"),
        ("OSS_COMMIT_OPEN_FROM_LOGGED", "false"),
    ])))
    .expect("valid");
    assert_eq!(off.commit_checkpoint_millis, None);
    let aged = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_COMMIT_STAGING", "true"),
        ("OSS_COMMIT_CHECKPOINT_MS", "2000"),
    ])))
    .expect("valid");
    assert_eq!(aged.commit_checkpoint_millis, Some(2_000));
    let age_alone = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_COMMIT_STAGING", "false"),
        ("OSS_COMMIT_LOGGED", "false"),
        ("OSS_COMMIT_OPEN_FROM_LOGGED", "false"),
        ("OSS_COMMIT_CHECKPOINT_MS", "5000"),
    ])))
    .expect("valid");
    assert_eq!(
        age_alone.commit_checkpoint_millis, None,
        "the switch is off"
    );
}

#[test]
fn a_checkpoint_age_outside_its_bounds_is_refused() {
    for age in ["1999", "150001"] {
        let refused = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_CHECKPOINT_MS", age)])));
        assert!(refused.is_err(), "{age}");
    }
    for age in ["2000", "150000"] {
        assert!(
            NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_CHECKPOINT_MS", age)]))).is_ok()
        );
    }
}

// AC-8
#[test]
fn commit_logging_and_opening_are_on_by_default_and_logging_needs_staging() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert!(on.commit_logged.writes() && on.commit_logged.opens());
    let off = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_COMMIT_LOGGED", "false"),
        ("OSS_COMMIT_OPEN_FROM_LOGGED", "false"),
    ])))
    .expect("valid");
    assert!(!off.commit_logged.writes());
    let writes =
        NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_OPEN_FROM_LOGGED", "false")])))
            .expect("valid");
    assert!(writes.commit_logged.writes() && !writes.commit_logged.opens());
    let alone = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_STAGING", "false")])));
    assert!(
        alone
            .expect_err("refused")
            .contains("needs OSS_COMMIT_STAGING")
    );
}

// AC-8
#[test]
fn opening_from_logged_commits_needs_logging() {
    let both = |opens: &str| {
        NodeConfig::from_lookup(lookup(&with(&[
            ("OSS_COMMIT_STAGING", "true"),
            ("OSS_COMMIT_LOGGED", "true"),
            ("OSS_COMMIT_OPEN_FROM_LOGGED", opens),
        ])))
    };
    assert!(both("true").expect("valid").commit_logged.opens());
    assert!(!both("false").expect("valid").commit_logged.opens());
    let alone = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_LOGGED", "false")])));
    assert!(
        alone
            .expect_err("refused")
            .contains("needs OSS_COMMIT_LOGGED")
    );
}
