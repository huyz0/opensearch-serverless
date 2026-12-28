//! docs/specs/metadata-on-state AC-51: a take's claim set on a holder.

// ARITH: test terms and extents are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeSet;

use oss_cluster::pins::{Applied, CommitKey, Files, MAX_AT_GENERATION, PinRefusal, ShardPins};

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

fn set(items: &[u32]) -> BTreeSet<u32> {
    items.iter().copied().collect()
}

fn ok(pins: &mut ShardPins<u32>, k: CommitKey, files: Files, extents: &[u32]) -> Vec<u32> {
    let Applied { released, refused } = pins.apply(k, files, extents);
    assert_eq!(refused, None, "{k:?} {files:?}");
    released
}

fn refused(pins: &mut ShardPins<u32>, k: CommitKey, files: Files) -> Option<PinRefusal> {
    pins.apply(k, files, &[99]).refused
}

/// A holder with the published commit (files 1 and 2, swapped over 4) and
/// `MAX_AT_GENERATION` writers' sets over 5 that never published.
fn full_at_five() -> ShardPins<u32> {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 4), Files::Whole, &[1, 2]);
    for term in 2..2 + MAX_AT_GENERATION as u64 {
        let extent = u32::try_from(term).unwrap() * 10;
        ok(&mut pins, key(term, 5), Files::Over(key(1, 4)), &[extent]);
    }
    pins
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_is_kept_past_the_writers_cap_and_takes_no_writer_slot() {
    let mut pins = full_at_five();
    assert_eq!(
        refused(&mut pins, key(10, 5), Files::Over(key(1, 4))),
        Some(PinRefusal::TooManyTerms)
    );
    // The claim adds nothing to the published commit's files.
    assert!(ok(&mut pins, key(10, 5), Files::Claim(Some(key(1, 4))), &[]).is_empty());
    assert_eq!(pins.set(key(10, 5)), Some(&set(&[1, 2])));
    assert_eq!(pins.claim_at(5), Some(key(10, 5)));
    // Writers are still capped: the claim is the generation's one extra set.
    assert_eq!(
        refused(&mut pins, key(11, 5), Files::Over(key(1, 4))),
        Some(PinRefusal::TooManyTerms)
    );
    assert_eq!(pins.sets(), MAX_AT_GENERATION + 2);
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_newer_claim_takes_the_older_ones_set_over_and_an_older_one_is_stale() {
    let mut pins = full_at_five();
    ok(&mut pins, key(10, 5), Files::Claim(Some(key(1, 4))), &[]);
    let before = pins.pinned();
    // A claim sent whole, in two parts.
    assert!(ok(&mut pins, key(12, 5), Files::Claim(None), &[1]).is_empty());
    assert!(ok(&mut pins, key(12, 5), Files::Claim(None), &[2]).is_empty());
    assert_eq!(pins.pinned(), before, "nothing let go, nothing added");
    assert!(!pins.keeps(key(10, 5)) && pins.keeps(key(12, 5)));
    assert_eq!(pins.claim_at(5), Some(key(12, 5)));
    assert_eq!(pins.sets(), MAX_AT_GENERATION + 2);
    assert_eq!(
        refused(&mut pins, key(11, 5), Files::Claim(Some(key(1, 4)))),
        Some(PinRefusal::Stale)
    );
    // The writer whose claim landed builds on it over the next generation.
    assert!(ok(&mut pins, key(12, 6), Files::Over(key(12, 5)), &[7]).is_empty());
    assert_eq!(pins.set(key(12, 6)), Some(&set(&[1, 2, 7])));
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_retakes_over_one_generation_never_wedge_it() {
    let mut pins = full_at_five();
    // Seven retakes in a row: each claims, and none lands.
    for term in 20..27 {
        ok(&mut pins, key(term, 5), Files::Claim(Some(key(1, 4))), &[]);
        assert_eq!(pins.sets(), MAX_AT_GENERATION + 2, "term {term}");
    }
    // The last one's claim landed: its commit over 6 keeps every set over
    // 5, and the next, over 7, proves them superseded.
    assert!(ok(&mut pins, key(26, 6), Files::Over(key(26, 5)), &[8]).is_empty());
    assert_eq!(pins.claim_at(5), Some(key(26, 5)));
    let mut gone = ok(&mut pins, key(26, 7), Files::Over(key(26, 6)), &[9]);
    gone.sort_unstable();
    assert_eq!(gone, vec![20, 30, 40, 50]);
    assert_eq!(pins.claim_at(5), None);
    assert_eq!(pins.pinned(), set(&[1, 2, 8, 9]));
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_over_a_set_not_kept_asks_for_the_whole_list_and_a_dropped_claim_is_forgotten() {
    let mut pins = full_at_five();
    assert_eq!(
        refused(&mut pins, key(10, 5), Files::Claim(Some(key(9, 4)))),
        Some(PinRefusal::NeedWhole)
    );
    assert_eq!(pins.claim_at(5), None);
    ok(&mut pins, key(10, 5), Files::Claim(None), &[1, 2]);
    assert!(pins.drop_set(key(10, 5)).is_empty());
    assert_eq!(pins.claim_at(5), None);
    // A claim at an older term is taken again once none is kept.
    ok(&mut pins, key(9, 5), Files::Claim(None), &[1, 2]);
    assert_eq!(pins.claim_at(5), Some(key(9, 5)));
    pins.clear();
    assert_eq!(pins.claim_at(5), None);
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_newer_claim_sent_in_parts_keeps_every_file_of_the_older_claims_commit() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 4), Files::Whole, &[1, 2]);
    // The older take's claim is kept whole; its swap will land late.
    ok(&mut pins, key(10, 5), Files::Claim(Some(key(1, 4))), &[]);
    // The newer take's claim arrives in parts: only the first so far.
    ok(&mut pins, key(12, 5), Files::Claim(None), &[1]);
    // The older claim's swap landed: the register is past 5, so a request
    // over 6 lets the sets over 4 go. Its commit (1 and 2) stays pinned.
    ok(&mut pins, key(12, 6), Files::Claim(None), &[1]);
    assert!(!pins.keeps(key(1, 4)));
    assert!(pins.pins(&1) && pins.pins(&2), "{:?}", pins.pinned());
}

// docs/specs/metadata-on-state AC-51
#[test]
fn ac51_a_claim_leaves_the_writers_their_four_sets() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 4), Files::Whole, &[1]);
    for term in 2..5 {
        ok(&mut pins, key(term, 5), Files::Over(key(1, 4)), &[]);
    }
    ok(&mut pins, key(9, 5), Files::Claim(Some(key(1, 4))), &[]);
    ok(&mut pins, key(5, 5), Files::Over(key(1, 4)), &[]);
    assert_eq!(
        refused(&mut pins, key(6, 5), Files::Over(key(1, 4))),
        Some(PinRefusal::TooManyTerms)
    );
}

// docs/specs/stock-ebs AC-20
#[test]
fn a_successors_claim_set_holds_only_the_commit_beside_a_deposed_writers_unfinished_set() {
    let mut pins = ShardPins::new();
    // The published commit, files 1 and 2, kept as a holder over 4.
    ok(&mut pins, key(2, 4), Files::Whole, &[1, 2]);
    // The deposed writer at term 2 asked over 5 for files 1, 2 and 3, and
    // file 3 never came: its set stays, as a retry would find it.
    ok(&mut pins, key(2, 5), Files::Whole, &[1, 2, 3]);
    // The successor at term 3 keeps the commit the register holds at 5 as
    // its claim set: its own slot, the deposed writer's file not in it.
    ok(&mut pins, key(3, 5), Files::Claim(None), &[1, 2]);
    assert_eq!(pins.set(key(3, 5)), Some(&set(&[1, 2])));
    // The take's claim over that set adds nothing it does not hold.
    ok(&mut pins, key(3, 5), Files::Claim(Some(key(3, 5))), &[]);
    assert_eq!(pins.set(key(3, 5)), Some(&set(&[1, 2])));
    assert_eq!(pins.claim_at(5), Some(key(3, 5)));
    // The deposed writer's retry lands in its own set, never the claim's.
    ok(&mut pins, key(2, 5), Files::Whole, &[3]);
    assert_eq!(pins.set(key(3, 5)), Some(&set(&[1, 2])));
}
