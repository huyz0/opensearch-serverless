//! docs/specs/metadata-on-state AC-51: a holder keeps a take's claim past
//! the cap on writers' sets over a generation, and still knows it as the
//! claim after a restart.

use std::sync::PoisonError;

use oss_cluster::pins::{CommitKey, Files, MAX_AT_GENERATION};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{LocalCopies, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

/// The `n`th 1,000-byte run of a blob the store holds.
fn file(n: u64) -> CopyFile {
    CopyFile {
        key: "pack/p".to_owned(),
        offset: n.checked_mul(1_000).expect("a small run"),
        len: 1_000,
    }
}

fn hold(
    copies: &LocalCopies,
    k: CommitKey,
    shape: Files,
    files: &[CopyFile],
) -> Result<(), CopyFailure> {
    copies.copy(("i/0", Some("logs")), k, shape, files)
}

fn claim_at(copies: &LocalCopies, generation: u64) -> Option<CommitKey> {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .by_shard
        .get("i/0")
        .and_then(|held| held.pins.claim_at(generation))
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_is_kept_past_the_cap_and_is_still_the_claim_after_a_restart() {
    let dir = TempDir::new("pins-claim");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        hold(&copies, key(1, 4), Files::Whole, &[file(0)]).unwrap();
        for term in 2..2 + MAX_AT_GENERATION as u64 {
            let extent = file(term);
            hold(&copies, key(term, 5), Files::Over(key(1, 4)), &[extent]).unwrap();
        }
        // Another writer's set over 5 has no room; a take's claim has.
        assert_eq!(
            hold(&copies, key(9, 5), Files::Over(key(1, 4)), &[]),
            Err(CopyFailure::NoRoom)
        );
        hold(&copies, key(9, 5), Files::Claim(Some(key(1, 4))), &[]).unwrap();
        assert_eq!(claim_at(&copies, 5), Some(key(9, 5)));
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert_eq!(claim_at(&copies, 5), Some(key(9, 5)), "replayed as a claim");
    // An older take's claim is stale; a newer one takes the set over.
    assert_eq!(
        hold(&copies, key(8, 5), Files::Claim(Some(key(1, 4))), &[]),
        Err(CopyFailure::Stale)
    );
    hold(&copies, key(10, 5), Files::Claim(Some(key(1, 4))), &[]).unwrap();
    assert_eq!(claim_at(&copies, 5), Some(key(10, 5)));
    // Its taker publishes over 6 as an increment over the claim.
    hold(&copies, key(10, 6), Files::Over(key(10, 5)), &[file(20)]).unwrap();
}
