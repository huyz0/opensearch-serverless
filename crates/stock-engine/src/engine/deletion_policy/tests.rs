//! Cases of `CombinedDeletionPolicyTests` (server, 3.10.0).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use lucene_index::deletion_policy::{IndexCommit, IndexDeletionPolicy};

use super::CombinedDeletionPolicy;

fn commit(
    generation: i64,
    translog_uuid: &str,
    local_checkpoint: i64,
    max_seq_no: i64,
) -> IndexCommit {
    IndexCommit::new(
        generation,
        format!("segments_{generation}"),
        vec![format!("segments_{generation}")],
        1,
        vec![
            ("translog_uuid".to_owned(), translog_uuid.to_owned()),
            ("local_checkpoint".to_owned(), local_checkpoint.to_string()),
            ("max_seq_no".to_owned(), max_seq_no.to_string()),
        ],
    )
}

fn deleted(commits: &[IndexCommit]) -> Vec<bool> {
    commits.iter().map(IndexCommit::is_deleted).collect()
}

/// `testKeepCommitsAfterGlobalCheckpoint`, with this port's one change:
/// the safe and the newest commit stay, the ones between go; once the
/// global checkpoint passes the newest, only it stays.
#[test]
fn the_safe_and_the_newest_commit_stay() {
    let gcp = Arc::new(AtomicI64::new(-1));
    let policy = CombinedDeletionPolicy::new("t", Arc::clone(&gcp));
    let fresh = || {
        vec![
            commit(1, "t", 9, 9),
            commit(2, "t", 19, 19),
            commit(3, "t", 29, 29),
        ]
    };
    let mut commits = fresh();
    policy.on_commit(&mut commits).unwrap();
    assert_eq!(
        deleted(&commits),
        [false, true, false],
        "no safe commit: the oldest stays, and the newest"
    );
    assert_eq!(policy.safe_local_checkpoint(), 9);
    gcp.store(25, Ordering::Release);
    let mut commits = fresh();
    policy.on_commit(&mut commits).unwrap();
    assert_eq!(deleted(&commits), [true, false, false]);
    assert_eq!(policy.safe_local_checkpoint(), 19);
    gcp.store(29, Ordering::Release);
    let mut commits = fresh();
    policy.on_commit(&mut commits).unwrap();
    assert_eq!(deleted(&commits), [true, true, false]);
    assert_eq!(policy.safe_local_checkpoint(), 29);
}

/// The safe commit is chosen by its max sequence number, not its local
/// checkpoint: a commit with a gap below may still hold operations above
/// the global checkpoint.
#[test]
fn a_commit_is_safe_by_its_max_seq_no() {
    let gcp = Arc::new(AtomicI64::new(15));
    let policy = CombinedDeletionPolicy::new("t", gcp);
    let mut commits = vec![commit(1, "t", 5, 5), commit(2, "t", 10, 20)];
    policy.on_commit(&mut commits).unwrap();
    assert_eq!(deleted(&commits), [false, false]);
    assert_eq!(policy.safe_local_checkpoint(), 5);
}

/// `testDeleteInvalidCommits`: commits of another translog are deleted,
/// even when no commit of this one is safe yet.
#[test]
fn commits_of_another_translog_go() {
    let gcp = Arc::new(AtomicI64::new(-1));
    let policy = CombinedDeletionPolicy::new("new", Arc::clone(&gcp));
    let mut commits = vec![
        commit(1, "old", 50, 50),
        commit(2, "old", 60, 60),
        commit(3, "new", 70, 70),
    ];
    policy.on_init(&mut commits).unwrap();
    assert_eq!(deleted(&commits), [true, true, false]);
    assert_eq!(policy.safe_local_checkpoint(), 70);
}

/// A commit without the checkpoints Java writes is refused, not guessed.
#[test]
fn a_commit_without_checkpoints_is_an_error() {
    let policy = CombinedDeletionPolicy::new("t", Arc::new(AtomicI64::new(5)));
    let mut commits = vec![IndexCommit::new(
        1,
        "segments_1",
        vec![],
        0,
        vec![("translog_uuid".to_owned(), "t".to_owned())],
    )];
    assert!(policy.on_commit(&mut commits).is_err());
    assert!(policy.on_init(&mut []).is_ok());
}
