//! docs/specs/ebs-drain AC-3: a held shard's index name survives a
//! restart through its pin log.

use std::sync::Arc;

use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{s3, start};
use crate::copy_confirm::CopyFiles;

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

fn file(key: &str, offset: u64, len: u64) -> CopyFile {
    CopyFile {
        key: key.to_owned(),
        offset,
        len,
    }
}

/// What `held_shards` answers for shard `i/0` of index `logs`.
pub(super) fn logs_held() -> Vec<(String, Option<Arc<str>>)> {
    vec![("i/0".to_owned(), Some(Arc::from("logs")))]
}

// docs/specs/ebs-drain AC-3
#[test]
fn ac3_a_held_shards_index_name_survives_a_restart() {
    let dir = TempDir::new("pins-named");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        copies
            .copy(
                ("i/0", Some("logs")),
                key(1, 5),
                Files::Whole,
                &[file("seg/a", 0, 1_000)],
            )
            .unwrap();
        copies
            .copy(
                ("i/1", None),
                key(1, 5),
                Files::Whole,
                &[file("pack/p", 0, 1_000)],
            )
            .unwrap();
        // A log started without the name records it at the next change.
        copies
            .copy(
                ("i/1", Some("metrics")),
                key(1, 6),
                Files::Over(key(1, 5)),
                &[],
            )
            .unwrap();
        // A later request without the name keeps the one recorded.
        copies
            .copy(("i/0", None), key(1, 6), Files::Over(key(1, 5)), &[])
            .unwrap();
        let mut live = copies.held_shards();
        live.sort();
        let mut want = logs_held();
        want.push(("i/1".to_owned(), Some("metrics".into())));
        assert_eq!(live, want);
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    let mut held = copies.held_shards();
    held.sort();
    let mut want = logs_held();
    want.push(("i/1".to_owned(), Some("metrics".into())));
    assert_eq!(held, want);
}

// docs/specs/ebs-drain AC-8
#[test]
fn ac8_the_sets_kept_at_a_generation_or_above_are_listed_in_order() {
    let dir = TempDir::new("pins-from");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    let shard = ("i/0", Some("logs"));
    copies
        .copy(shard, key(1, 5), Files::Whole, &[file("seg/a", 0, 1_000)])
        .unwrap();
    copies
        .copy(
            shard,
            key(1, 6),
            Files::Over(key(1, 5)),
            &[file("pack/p", 0, 500)],
        )
        .unwrap();
    let from = |g| {
        copies
            .sets_from("i/0", g)
            .into_iter()
            .map(|(k, files)| (k.generation, files.to_vec()))
            .collect::<Vec<_>>()
    };
    let six = vec![file("pack/p", 0, 500), file("seg/a", 0, 1_000)];
    assert_eq!(
        from(5),
        [(5, vec![file("seg/a", 0, 1_000)]), (6, six.clone())]
    );
    assert_eq!(from(6), [(6, six)]);
    assert!(from(7).is_empty());
    assert!(copies.sets_from("i/9", 0).is_empty());
}
