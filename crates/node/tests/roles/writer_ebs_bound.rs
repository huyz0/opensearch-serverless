//! docs/specs/ebs-accept EA-vi design L: a shard on the quorum write log
//! whose records wait unpublished past the bound has its writes refused
//! 429 alone.

use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_testkit::TempDir;

use super::writer_ebs::{EBS, quorum, written};
use super::writer_opener::{create_with, failed, rig_with, write_doc};

#[test]
fn a_shard_past_the_unpublished_bound_is_refused_429_alone_until_it_publishes() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-bound");
    assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    create_with(&r, "durable", "u1", EBS);
    create_with(&r, "plain", "u2", b"{}");
    let never = br#"{"index.serverless.storage.mode":"ebs","index.refresh_interval":"-1"}"#;
    create_with(&r, "never", "u3", never);
    create_with(
        &r,
        "quick",
        "u4",
        br#"{"index.serverless.write_log":"quorum"}"#,
    );
    r.role.set_unpublished_bound(Duration::from_secs(1));
    let doc = r#"{"n":1}"#;
    assert!(written(&write_doc(&r.role, "durable", "1", doc)));
    assert!(written(&write_doc(&r.role, "plain", "1", doc)));
    assert!(written(&write_doc(&r.role, "never", "1", doc)));
    assert!(written(&write_doc(&r.role, "quick", "1", doc)));
    r.clock.store(1_000, Ordering::SeqCst);
    assert!(
        written(&write_doc(&r.role, "durable", "2", doc)),
        "at the bound"
    );
    r.clock.store(1_001, Ordering::SeqCst);
    let (status, reason) = failed(&write_doc(&r.role, "durable", "3", doc));
    assert_eq!(status, 429, "{reason}");
    assert!(reason.contains("max_unpublished_millis"), "{reason}");
    let (status, reason) = failed(&write_doc(&r.role, "quick", "2", doc));
    assert_eq!(
        status, 429,
        "a hybrid index on the quorum log too: {reason}"
    );
    assert!(
        written(&write_doc(&r.role, "plain", "2", doc)),
        "a hybrid shard writes on"
    );
    assert!(
        written(&write_doc(&r.role, "never", "2", doc)),
        "an index publishing only by count is never refused so"
    );
    assert_eq!(r.role.unpublished_refused(), 2);
    let pass = r.role.publish_due();
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert!(
        written(&write_doc(&r.role, "durable", "3", doc)),
        "published: nothing waits"
    );
    r.role.set_unpublished_bound(Duration::ZERO);
    r.clock.store(1_000_000, Ordering::SeqCst);
    assert!(written(&write_doc(&r.role, "durable", "4", doc)), "off");
}

#[test]
fn past_the_node_backstop_every_quorum_log_write_is_refused_429() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-backstop");
    let committer = quorum(&r, &dir);
    assert!(r.role.with_quorum_log(std::sync::Arc::clone(&committer)));
    create_with(&r, "durable", "u1", EBS);
    create_with(&r, "other", "u3", EBS);
    create_with(&r, "plain", "u2", b"{}");
    r.role.set_unpublished_bytes(1);
    let doc = r#"{"n":1}"#;
    assert!(written(&write_doc(&r.role, "durable", "1", doc)));
    assert!(
        written(&write_doc(&r.role, "other", "1", doc)),
        "counted only by the upkeep"
    );
    committer.quorum_upkeep();
    for index in ["durable", "other"] {
        let (status, reason) = failed(&write_doc(&r.role, index, "2", doc));
        assert_eq!(status, 429, "{reason}");
        assert!(reason.contains("max_unpublished_bytes"), "{reason}");
    }
    assert!(
        written(&write_doc(&r.role, "plain", "1", doc)),
        "the S3 log writes on"
    );
    let (_, unpublished) = r.role.quorum_log_section_stats().expect("stats");
    assert_eq!(unpublished.refused_node, 2);
    assert!(unpublished.held_bytes > 1);
    r.role.set_unpublished_bytes(0);
    assert!(written(&write_doc(&r.role, "durable", "2", doc)), "off");
}
