//! docs/specs/hybrid-quorum-log AC-2: the routing of an index on the
//! quorum write log.

use super::*;
use crate::write_log::storage_quorum_logged;
use oss_format::IndexRecord;

// docs/specs/hybrid-quorum-log AC-2
#[test]
fn a_hybrid_index_with_the_quorum_write_log_is_quorum_logged_and_keeps_the_hybrid_gate() {
    let routed = |settings: &'static [u8]| {
        let mut record = IndexRecord::new("i", "u1", 1);
        record.settings = settings;
        let (info, _) = info(&record).expect("routed");
        (info.quorum_logged, info.copy_gate)
    };
    assert_eq!(routed(b"{}"), (false, None));
    assert_eq!(
        routed(br#"{"index.serverless.write_log":"s3"}"#),
        (false, None)
    );
    assert_eq!(
        routed(br#"{"index.serverless.write_log":"quorum"}"#),
        (true, None)
    );
    assert_eq!(
        routed(br#"{"index":{"serverless":{"write_log":"quorum","storage":{"mode":"hybrid"}}}}"#),
        (true, None)
    );
    assert_eq!(
        routed(br#"{"index.serverless.write_log":"quorum","index.serverless.copies.publish_gate":"observe"}"#),
        (true, Some(IndexGate::Observe))
    );
    assert_eq!(
        routed(br#"{"index.serverless.storage.mode":"ebs","index.serverless.write_log":"s3"}"#),
        (true, Some(IndexGate::Enforce))
    );
    assert!(storage_quorum_logged(
        br#"{"index.serverless.write_log":"quorum"}"#
    ));
    assert!(!storage_quorum_logged(
        br#"{"index.serverless.write_log":"s3"}"#
    ));
    // Only the text `quorum` counts: a create refuses any other value.
    for other in [
        &br#"{"index.serverless.write_log":"QUORUM"}"#[..],
        br#"{"index.serverless.write_log":"tape"}"#,
        br#"{"index.serverless.write_log":["quorum"]}"#,
    ] {
        assert!(!storage_quorum_logged(other));
    }
    assert!(storage_quorum_logged(b"not json"));
    assert!(!storage_quorum_logged(b""));
}
