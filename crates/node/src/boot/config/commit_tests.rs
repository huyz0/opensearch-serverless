//! The commit staging variables.
use super::super::tests::{FS, lookup, with};
use super::super::*;

#[test]
fn commit_staging_is_on_by_default_and_starts_at_a_minute() {
    let on = NodeConfig::from_lookup(lookup(FS)).expect("valid");
    assert_eq!(on.commit_checkpoint_millis, Some(60_000));
    let off = NodeConfig::from_lookup(lookup(&with(&[
        ("OSS_COMMIT_STAGING", "false"),
        ("OSS_COMMIT_LOGGED", "false"),
        ("OSS_COMMIT_OPEN_FROM_LOGGED", "false"),
    ])))
    .expect("valid");
    assert_eq!(off.commit_checkpoint_millis, None);
}

#[test]
fn the_checkpoint_variable_is_never_read_whatever_it_says() {
    for age in ["2000", "1999", "150001", "soon"] {
        let config = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_CHECKPOINT_MS", age)])))
            .expect("not refused");
        assert_eq!(config.commit_checkpoint_millis, Some(60_000), "{age}");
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
    // docs/specs/dynamic-commit-and-painless-limits AC-8: without staging,
    // logging and opening are off rather than refused.
    let alone = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_STAGING", "false")])))
        .expect("not refused");
    assert_eq!(alone.commit_checkpoint_millis, None);
    assert_eq!(alone.commit_logged, commits::Logged::Off);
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
    let alone = NodeConfig::from_lookup(lookup(&with(&[("OSS_COMMIT_LOGGED", "false")])))
        .expect("not refused");
    assert_eq!(alone.commit_logged, commits::Logged::Off);
}
