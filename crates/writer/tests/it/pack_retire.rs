//! docs/specs/pack-retirement: a departed node's packs are listed once, and
//! the listing finds packs a ledger hides.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{node_pack_key, pack_retired_key};
use oss_writer::pack::{MAX_RETIRED_KEYS, PackCollector, PackIndexStore, PackLedger, PackRetirer};

use crate::pack_collect_sync::{
    MIN, NODE, Nothing, dynstore, emulator, exists, pack, run, run_as, writer_with_ledger,
};

fn retired_exists(e: &Arc<Emulator>, node: &str) -> bool {
    let mut buf = vec![0u8; 1 << 16];
    e.read_register(&pack_retired_key("", node).expect("key"), &mut buf)
        .expect("read")
        .is_some()
}

fn collector(e: &Arc<Emulator>) -> PackCollector {
    PackCollector::new(dynstore(e), "", 100).with_retirement(4)
}

/// A Java node whose ledger reserved 8 ordinals of epoch 1 while a pack sits
/// at ordinal 20, behind a gap: only a listing finds it.
fn hidden(e: &Arc<Emulator>) {
    writer_with_ledger(e, 1, 8);
    pack(e, 1, 0);
    pack(e, 1, 20);
    e.advance_clock(16 * MIN);
}

// AC-1
#[test]
fn a_pack_behind_a_gap_is_found_and_deleted() {
    let e = emulator();
    hidden(&e);
    let refs = Nothing::default();
    let mut c = collector(&e);
    for w in 100..104 {
        run(&mut c, w, &refs);
    }
    assert!(!exists(&e, 1, 0), "the ordinal the ledger names");
    assert!(!exists(&e, 1, 20), "the ordinal behind the gap");
}

/// The control: without retirement the hidden pack stays, so the test above
/// proves the listing and not the judge.
#[test]
fn without_retirement_the_hidden_pack_stays() {
    let e = emulator();
    hidden(&e);
    let refs = Nothing::default();
    let mut c = PackCollector::new(dynstore(&e), "", 100);
    for w in 100..104 {
        run(&mut c, w, &refs);
    }
    assert!(!exists(&e, 1, 0));
    assert!(exists(&e, 1, 20));
    assert_eq!(
        e.meter().count(S3Op::List),
        0,
        "AC-7: no retirement, no LIST"
    );
}

// AC-2
#[test]
fn a_node_is_listed_once_across_passes_and_restarts() {
    let e = emulator();
    hidden(&e);
    let refs = Nothing::default();
    let mut c = collector(&e);
    run(&mut c, 100, &refs);
    let lists = e.meter().count(S3Op::List);
    assert!(lists >= 1, "the first sight lists");
    for w in 101..106 {
        run(&mut c, w, &refs);
    }
    let mut again = collector(&e);
    for w in 106..110 {
        run(&mut again, w, &refs);
    }
    assert_eq!(e.meter().count(S3Op::List), lists, "never listed again");
}

// AC-3
#[test]
fn two_retirements_record_one_listing() {
    let e = emulator();
    hidden(&e);
    let a = PackRetirer::new(dynstore(&e), "");
    let reads = e.meter().count(S3Op::Get);
    let first = a.retire(NODE).expect("first");
    assert_eq!(
        e.meter().count(S3Op::Get).saturating_sub(reads),
        1,
        "one read of the absent record, and the create is not read back"
    );
    let lists = e.meter().count(S3Op::List);
    let second = PackRetirer::new(dynstore(&e), "")
        .retire(NODE)
        .expect("second");
    assert_eq!(first, second);
    assert_eq!(e.meter().count(S3Op::List), lists, "the second reads");
}

// AC-4
#[test]
fn a_node_over_the_cap_is_recorded_and_never_listed_again() {
    let e = emulator();
    writer_with_ledger(&e, 1, 8);
    let epochs = u64::try_from(MAX_RETIRED_KEYS / 1000).expect("small") + 1;
    for epoch in 1..=epochs {
        for ordinal in 0..1000 {
            pack(&e, epoch, ordinal);
        }
    }
    e.advance_clock(16 * MIN);
    let refs = Nothing::default();
    let mut c = collector(&e);
    run(&mut c, 100, &refs);
    let record = PackRetirer::new(dynstore(&e), "")
        .read(NODE)
        .expect("read")
        .expect("made");
    assert!(record.is_over_cap());
    let lists = e.meter().count(S3Op::List);
    for w in 101..105 {
        run(&mut c, w, &refs);
    }
    assert_eq!(e.meter().count(S3Op::List), lists);
    assert!(exists(&e, 1, 500), "nothing is judged or deleted");
}

// AC-5
#[test]
fn at_most_four_nodes_are_retired_a_pass() {
    let e = emulator();
    let index = PackIndexStore::new(dynstore(&e), "");
    for n in 0..6 {
        let node = format!("java-{n}");
        index.add(&node, 1).expect("indexed");
        PackLedger::new(dynstore(&e), "", &node)
            .expect("ledger")
            .reserve(1, 8)
            .expect("reserved");
        let key = node_pack_key("", &node, 1, 3).expect("key");
        e.put(&key, &mut SliceSource::new(b"pack"), &mut [0; 16])
            .expect("put");
    }
    let refs = Nothing::default();
    let mut c = collector(&e);
    run(&mut c, 100, &refs);
    let made = (0..6)
        .filter(|n| retired_exists(&e, &format!("java-{n}")))
        .count();
    assert_eq!(made, 4);
    run(&mut c, 101, &refs);
    let made = (0..6)
        .filter(|n| retired_exists(&e, &format!("java-{n}")))
        .count();
    assert_eq!(made, 6, "the rest the next pass");
}

// AC-6
#[test]
fn a_live_node_and_a_node_with_a_sidecar_are_not_retired() {
    let e = emulator();
    // Epoch 1 is finished, so the live node's pass judges it and writes a
    // sidecar.
    writer_with_ledger(&e, 1, 8);
    PackLedger::new(dynstore(&e), "", NODE)
        .expect("ledger")
        .reserve(2, 8)
        .expect("second epoch");
    pack(&e, 1, 3);
    e.advance_clock(16 * MIN);
    let refs = Nothing::default();
    let mut c = collector(&e);
    run_as(&mut c, 100, &refs, true);
    run_as(&mut c, 101, &refs, true);
    assert!(!retired_exists(&e, NODE), "a live node is not retired");
    assert_eq!(e.meter().count(S3Op::List), 0);
    // Gone now, but it has a sidecar: the ledger path is the one it follows.
    run(&mut c, 102, &refs);
    run(&mut c, 103, &refs);
    assert!(
        !retired_exists(&e, NODE),
        "a node with a sidecar is not retired"
    );
    assert_eq!(e.meter().count(S3Op::List), 0);
}

/// `packs` packs of `NODE` spread over `epochs` epochs, a thousand to an epoch.
fn many(e: &Arc<Emulator>, epochs: u64, extra: u64) {
    for epoch in 1..=epochs {
        for ordinal in 0..1000 {
            pack(e, epoch, ordinal);
        }
    }
    for ordinal in 0..extra {
        pack(e, epochs.saturating_add(1), ordinal);
    }
}

// AC-4: the key cap is exact.
#[test]
fn exactly_the_cap_is_listed_and_one_more_is_not() {
    let e = emulator();
    many(&e, 10, 0);
    let at = PackRetirer::new(dynstore(&e), "").retire(NODE).expect("at");
    assert!(!at.is_over_cap(), "10,000 packs are listed");
    let e = emulator();
    many(&e, 10, 1);
    let over = PackRetirer::new(dynstore(&e), "")
        .retire(NODE)
        .expect("over");
    assert!(over.is_over_cap(), "10,001 are not");
}

// AC-4: so is the epoch cap.
#[test]
fn exactly_the_epoch_cap_is_listed_and_one_more_is_not() {
    let cap = u64::try_from(oss_format::MAX_SIDECAR_EPOCHS).expect("small");
    let e = emulator();
    for epoch in 1..=cap {
        pack(&e, epoch, 0);
    }
    let at = PackRetirer::new(dynstore(&e), "").retire(NODE).expect("at");
    assert!(!at.is_over_cap(), "1,800 epochs are listed");
    pack(&e, cap.saturating_add(1), 0);
    let e2 = emulator();
    for epoch in 1..=cap.saturating_add(1) {
        pack(&e2, epoch, 0);
    }
    let over = PackRetirer::new(dynstore(&e2), "")
        .retire(NODE)
        .expect("over");
    assert!(over.is_over_cap(), "1,801 are not");
}

#[test]
fn a_retirer_names_itself_when_debugged() {
    let e = emulator();
    assert!(format!("{:?}", PackRetirer::new(dynstore(&e), "b/")).contains("PackRetirer"));
}
