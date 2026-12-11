//! Error responses shared by repository and snapshot operations.

use oss_blob::BlobError;
use oss_meta::{
    CaptureError, MetaError, RepositoryWriteError, RestoreError, SnapshotReadError, TakeError,
};
use oss_rest::RestError;
use serde_json::Value;

use super::{failed, write_failed};
use crate::snapshot_restore_route::restore_failed;
use crate::snapshot_take_route::{captured, taken};

fn assert_problem(error: RestError, status: u16, kind: &str, message: &str) {
    assert_eq!(error.status(), status, "{kind}");
    let mut encoded = Vec::new();
    error.write_body(&mut encoded).expect("error body");
    let body: Value = serde_json::from_slice(&encoded).expect("JSON error");
    assert_eq!(body["status"], status, "{body}");
    assert_eq!(body["error"]["type"], kind, "{body}");
    assert!(
        body["error"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(message)),
        "{body}",
    );
    assert_eq!(body["error"]["root_cause"][0]["type"], kind, "{body}");
}

#[test]
fn repository_inventory_distinguishes_store_failure_from_bad_metadata_and_bounds() {
    for (error, status, kind, reason) in [
        (
            RepositoryWriteError::TooManyMarkers,
            500,
            "too_many_snapshots_to_check",
            "snapshot",
        ),
        (
            RepositoryWriteError::Blob(BlobError::Unavailable),
            503,
            "metadata_unavailable",
            "store unavailable",
        ),
        (
            RepositoryWriteError::Snapshot(SnapshotReadError::KeyMismatch),
            500,
            "repository_failure",
            "does not match its key",
        ),
    ] {
        assert_problem(write_failed(&error), status, kind, reason);
    }
    for (error, status, kind, reason) in [
        (
            SnapshotReadError::Blob(BlobError::Unavailable),
            503,
            "metadata_unavailable",
            "store unavailable",
        ),
        (
            SnapshotReadError::TooManyRepositories,
            400,
            "too_many_repositories",
            "repositories",
        ),
        (
            SnapshotReadError::KeyMismatch,
            500,
            "snapshot_unreadable",
            "does not match its key",
        ),
    ] {
        assert_problem(failed(&error), status, kind, reason);
    }
}

#[test]
fn snapshot_take_refusals_keep_the_requested_identity_and_retryability() {
    for (error, status, kind, reason) in [
        (
            TakeError::AlreadyExists,
            400,
            "snapshot_already_exists",
            "[backup:index-2026]",
        ),
        (
            TakeError::KeyTooLong,
            400,
            "invalid_snapshot_name_exception",
            "[backup:index-2026]",
        ),
        (
            TakeError::RecordTooLarge(1234),
            413,
            "snapshot_record_too_large",
            "1234 bytes",
        ),
        (
            TakeError::Conflict("a concurrent take won"),
            409,
            "snapshot_conflict",
            "a concurrent take won",
        ),
        (
            TakeError::Blob(BlobError::Unavailable),
            503,
            "metadata_unavailable",
            "store unavailable",
        ),
        (
            TakeError::NoGeneration,
            500,
            "snapshot_failure",
            "storage generation",
        ),
    ] {
        assert_problem(taken(error, "backup", "index-2026"), status, kind, reason);
    }
    for (error, status, kind, reason) in [
        (
            CaptureError::IsAlias,
            400,
            "illegal_argument_exception",
            "[live-index] is an alias",
        ),
        (
            CaptureError::Restoring,
            503,
            "cluster_block_exception",
            "restor",
        ),
        (
            CaptureError::Unsupported("shard layout"),
            501,
            "unsupported_snapshot_layout",
            "[live-index]",
        ),
        (
            CaptureError::OnNodeDisks,
            501,
            "unsupported_operation_exception",
            "node disks",
        ),
        (
            CaptureError::NothingPublished(3),
            409,
            "nothing_published",
            "shard 3",
        ),
        (
            CaptureError::Replaced,
            409,
            "snapshot_conflict",
            "the index changed",
        ),
        (
            CaptureError::Meta(MetaError::Blob(BlobError::Unavailable)),
            503,
            "metadata_unavailable",
            "store unavailable",
        ),
        (
            CaptureError::Meta(MetaError::InvalidArgument("invalid capture")),
            500,
            "snapshot_failure",
            "invalid capture",
        ),
    ] {
        assert_problem(captured(error, "live-index"), status, kind, reason);
    }
}

#[test]
fn snapshot_restore_identifies_the_target_of_a_conflict_or_unsupported_capture() {
    for (error, status, kind, reason) in [
        (
            RestoreError::Unsupported("snapshot manifest version"),
            501,
            "unsupported_snapshot_content",
            "[restored]",
        ),
        (
            RestoreError::Conflict { shard: 4 },
            409,
            "restore_conflict",
            "shard 4 of [restored]",
        ),
        (
            RestoreError::Meta(MetaError::AlreadyExists),
            400,
            "index_already_exists",
            "[restored]",
        ),
        (
            RestoreError::Blob(BlobError::Unavailable),
            503,
            "metadata_unavailable",
            "store unavailable",
        ),
        (
            RestoreError::Cancelled,
            500,
            "restore_failure",
            "node is stopping",
        ),
    ] {
        assert_problem(restore_failed(error, "restored"), status, kind, reason);
    }
}
