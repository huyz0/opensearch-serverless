//! docs/specs/ebs-holdings AC-4 and AC-7: claims, fencing and clearing.

use std::sync::atomic::Ordering;

use oss_cluster::holdings::{CHUNKS, Cleared, Holdings, HoldingsError, chunk_of};
use oss_format::holdings_owner_key;

use super::{Counted, chunk_key, claim, in_chunk, names, read, sorted};

fn owner_key() -> String {
    holdings_owner_key("b/", "node-1").unwrap()
}

fn clear(state: &Counted, dead: &str, repaired: &dyn Fn(&str) -> bool) -> Cleared {
    Holdings::clear(state, "b/", "node-1", dead, repaired).unwrap()
}

// docs/specs/ebs-holdings AC-4
#[test]
fn ac4_a_restarted_process_takes_the_record_over_and_fences_the_old_one() {
    let state = Counted::new();
    let old = claim(&state, "e1");
    let a = "u-a/0";
    let far = in_chunk("u-far", chunk_of(a).saturating_add(1) % CHUNKS, 0);
    old.apply(&[a, &far], &[]).unwrap();
    let new = claim(&state, "e2");
    assert!(!old.owned().unwrap());
    assert!(new.owned().unwrap());
    // Clearing the old process while the new one owns the record deletes
    // nothing: the record, names it inherited included, is the new one's.
    assert_eq!(
        clear(&state, "e1", &|_: &str| true),
        Cleared {
            live: true,
            ..Cleared::default()
        }
    );
    assert_eq!(read(&state), sorted(&[a, &far]));
    assert!(new.owned().unwrap());
    // The new process's first change to a chunk the old one wrote keeps
    // its names and writes the chunk under the new name.
    let c = in_chunk("u-c", chunk_of(a), 0);
    new.add(&c).unwrap();
    assert_eq!(read(&state), sorted(&[a, &c, &far]));
    // The old process's write to that chunk is fenced and writes nothing.
    let d = in_chunk("u-d", chunk_of(a), 0);
    assert_eq!(old.add(&d), Err(HoldingsError::Fenced));
    assert_eq!(old.remove(&c), Err(HoldingsError::Fenced));
    // Even a no-op change to a chunk another process wrote rewrites it
    // under the new name, so the old one can no longer touch it.
    new.add(&far).unwrap();
    assert_eq!(old.remove(&far), Err(HoldingsError::Fenced));
    assert_eq!(read(&state), sorted(&[a, &c, &far]));
    // When the new process dies, everything is cleared, whoever wrote it.
    assert_eq!(
        clear(&state, "e2", &|_: &str| true),
        Cleared {
            deleted: 2,
            kept: 0,
            live: false
        }
    );
    assert!(read(&state).is_empty());
    assert!(!new.owned().unwrap());
}

// docs/specs/ebs-holdings AC-4: a claim racing a newer one stands down
#[test]
fn ac4_a_claim_that_finds_a_newer_owner_on_its_reread_is_fenced() {
    let state = Counted::new();
    drop(claim(&state, "e1"));
    *state.rewrite_after_read.lock().unwrap() = Some((owner_key(), Some(b"e3".to_vec())));
    let late = Holdings::claim(
        std::sync::Arc::clone(&state) as std::sync::Arc<dyn oss_blob::StateStore>,
        "b/",
        "node-1",
        "e2",
    );
    assert!(matches!(late, Err(HoldingsError::Fenced)));
    assert!(
        claim(&state, "e3").owned().unwrap(),
        "the newer claim stands"
    );
}

// docs/specs/ebs-holdings AC-4: a stale cache of the owning process
#[test]
fn ac4_a_stale_chunk_conflicts_rereads_and_keeps_the_other_write() {
    let state = Counted::new();
    let first = claim(&state, "e1");
    let second = claim(&state, "e1");
    first.add("u-a/0").unwrap();
    second.add("u-a/0").unwrap();
    let (b, c) = (
        in_chunk("u-b", chunk_of("u-a/0"), 0),
        in_chunk("u-c", chunk_of("u-a/0"), 0),
    );
    first.add(&b).unwrap();
    let swaps = state.calls().1;
    second.add(&c).unwrap();
    assert_eq!(
        state.calls().1,
        swaps.saturating_add(2),
        "a conflict, then the write"
    );
    assert_eq!(read(&state), sorted(&["u-a/0", &b, &c]));
}

// docs/specs/ebs-holdings AC-4: a cleared process writes nothing new
#[test]
fn ac4_a_cleared_process_loses_its_claim_and_creates_no_chunk() {
    let state = Counted::new();
    let zombie = claim(&state, "e1");
    let (a, b) = (
        "u-a/0",
        in_chunk("u-b", chunk_of("u-a/0").saturating_add(1) % CHUNKS, 0),
    );
    zombie.apply(&[a, &b], &[]).unwrap();
    let cleared = clear(&state, "e1", &|shard: &str| shard == a);
    assert_eq!(
        cleared,
        Cleared {
            deleted: 1,
            kept: 1,
            live: false
        }
    );
    assert!(!zombie.owned().unwrap(), "the owner register went first");
    let c = in_chunk("u-c", chunk_of(a), 0);
    assert_eq!(zombie.add(&c), Err(HoldingsError::Fenced));
    assert_eq!(read(&state), std::slice::from_ref(&b));
}

// docs/specs/ebs-holdings AC-7
#[test]
fn ac7_clear_deletes_repaired_chunks_and_keeps_the_rest() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let all = names(20);
    for name in &all {
        holdings.add(name).unwrap();
    }
    let kept = all[0].clone();
    let chunks: std::collections::BTreeSet<usize> = all.iter().map(|n| chunk_of(n)).collect();
    let (reads, deletes) = (state.calls().0, state.deletes.load(Ordering::Relaxed));
    let cleared = clear(&state, "e1", &|shard: &str| shard != kept);
    let expected = Cleared {
        deleted: chunks.len().saturating_sub(1),
        kept: 1,
        live: false,
    };
    assert_eq!(cleared, expected);
    assert_eq!(
        state.calls().0.saturating_sub(reads),
        CHUNKS.saturating_add(1),
        "the owner, then each chunk"
    );
    assert_eq!(
        state
            .deletes
            .load(Ordering::Relaxed)
            .saturating_sub(deletes),
        chunks.len(),
        "the owner and each chunk"
    );
    assert_eq!(read(&state), std::slice::from_ref(&kept));
    assert!(!holdings.owned().unwrap());
    // A chunk rewritten between clear's read and its delete stays: the
    // delete carries the generation read.
    *state.rewrite_after_read.lock().unwrap() = Some((chunk_key(chunk_of(&kept)), None));
    assert_eq!(
        clear(&state, "e1", &|_: &str| true),
        Cleared {
            deleted: 0,
            kept: 1,
            live: false
        }
    );
    assert_eq!(read(&state), std::slice::from_ref(&kept));
    assert_eq!(
        clear(&state, "e1", &|_: &str| true),
        Cleared {
            deleted: 1,
            kept: 0,
            live: false
        }
    );
    assert!(read(&state).is_empty());
    assert_eq!(clear(&state, "e1", &|_: &str| true), Cleared::default());
}

// docs/specs/ebs-holdings AC-7: a claim between clear's read and its delete
#[test]
fn ac7_a_claim_racing_clear_keeps_the_owner_register_and_every_chunk() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    holdings.add("u-a/0").unwrap();
    *state.rewrite_after_read.lock().unwrap() = Some((owner_key(), Some(b"e2".to_vec())));
    assert_eq!(
        clear(&state, "e1", &|_: &str| true),
        Cleared {
            live: true,
            ..Cleared::default()
        }
    );
    assert_eq!(read(&state), ["u-a/0"]);
    assert!(claim(&state, "e2").owned().unwrap());
}

// docs/specs/ebs-repair AC-1
#[test]
fn clear_keeps_a_chunk_a_process_that_claimed_after_the_owner_went_took_over() {
    let state = Counted::new();
    let dead = claim(&state, "e1");
    let a = "u-a/0";
    let far = in_chunk("u-far", chunk_of(a).saturating_add(1) % CHUNKS, 0);
    dead.apply(&[a, &far], &[]).unwrap();
    // A revived process claims as soon as the owner register is deleted,
    // and its reconcile takes the first chunk over before clear reads it.
    let a_chunk = chunk_key(chunk_of(a));
    let theirs = oss_format::encode_holdings_chunk("e2", [a].into_iter());
    *state.after_delete.lock().unwrap() = Some((
        owner_key(),
        vec![
            (owner_key(), b"e2".to_vec()),
            (a_chunk, theirs.into_bytes()),
        ],
    ));
    let cleared = clear(&state, "e1", &|_: &str| true);
    assert_eq!(
        cleared,
        Cleared {
            deleted: 1,
            kept: 1,
            live: false
        }
    );
    assert_eq!(
        read(&state),
        vec![a.to_owned()],
        "the revived process's chunk stays"
    );
}

// docs/specs/ebs-repair AC-1: a chunk an older process left, with no claimant
#[test]
fn clear_deletes_an_older_processs_chunk_while_nobody_claims() {
    let state = Counted::new();
    let older = claim(&state, "e0");
    let a = "u-a/0";
    older.add(a).unwrap();
    // `dead` claimed, then died before its reconcile rewrote e0's chunk.
    drop(claim(&state, "e1"));
    assert_eq!(
        clear(&state, "e1", &|_: &str| true),
        Cleared {
            deleted: 1,
            kept: 0,
            live: false
        }
    );
    assert!(read(&state).is_empty());
}
