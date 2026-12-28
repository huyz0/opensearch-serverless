//! docs/specs/stock-switch AC-14: what a stock delta refuses, changing
//! nothing, and what it finishes rather than redoes.

use std::sync::Arc;

use oss_blob::SwapOutcome;
use oss_blob::state::StateStore;
use oss_meta::{
    CopyBuffers, DeltaTerm, Landed, RestoreError, SnapshotRestorer, StockLanding, StockShardCopy,
    StockSource,
};

use crate::stock_delta_support;

#[allow(clippy::wildcard_imports)]
use stock_delta_support::*;

#[test]
fn a_delta_at_or_below_the_landed_term_another_index_a_lost_listing_or_a_head_not_taken_changes_nothing()
 {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    let before = untouched(&w);
    assert!(!before.2);
    // The first landing's manifest is term 1: a delta must be above it.
    assert!(matches!(
        land(&w, &w.second, "S2", 1),
        Err(RestoreError::NoDelta { .. })
    ));
    assert_eq!(untouched(&w), before);
    let held = Term(
        Err("another node holds the shard's head"),
        Default::default(),
    );
    assert!(matches!(
        land_as(&w, &w.second, "S2", &held, &|| true),
        Err(RestoreError::NoDelta {
            why: "another node holds the shard's head",
            ..
        })
    ));
    assert_eq!(untouched(&w), before);
    let from = StockSource {
        store: &*w.src,
        prefix: SOURCE,
    };
    let other = StockShardCopy {
        index_id: "OTHER",
        shard: 0,
        files: &w.second,
    };
    let (mut r, mut wr) = (vec![0u8; 4096], vec![0u8; 4096]);
    let got = SnapshotRestorer::new(Arc::clone(&w.dst), "").land_stock_shard(
        &from,
        &other,
        ("logs", "UUID"),
        StockLanding {
            snapshot_uuid: "S2",
            term: &Term::at(5),
        },
        &mut CopyBuffers {
            read: &mut r,
            write: &mut wr,
        },
        &|| true,
    );
    assert!(matches!(got, Err(RestoreError::NoDelta { .. })));
    assert_eq!(untouched(&w), before);
    w.src.delete(&format!("{DIR}snap-S1.dat")).unwrap();
    let unasked = Term::at(5);
    assert!(matches!(
        land_as(&w, &w.second, "S2", &unasked, &|| true),
        Err(RestoreError::NoDelta { .. })
    ));
    assert_eq!(unasked.1.get(), 0, "refused before the head is taken");
    assert_eq!(untouched(&w), before);
}

#[test]
fn a_pending_record_whose_manifest_never_swapped_lands_even_with_the_same_names_and_lengths() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    // S4 names S1's files with S1's lengths, but `_1.si` is another blob
    // with other bytes.
    let other = stored(&*w.src, "__b4", "_1.si", b"info two");
    assert_eq!(other.length, w.first[1].length);
    let fourth = vec![w.first[0].clone(), other];
    listing(&*w.src, "S4", &fourth);
    // As if an attempt at S4 died after its pending record, before its
    // manifest swap.
    let (_, generation) = manifest(&w);
    let mut buf = vec![0u8; 1024];
    let at = state(&w).read(&record_key(), &mut buf).unwrap().unwrap();
    let pending = format!("stock-landing 1\nindex IDX\nsnapshot S4\npending {generation} S1\n");
    assert!(matches!(
        state(&w)
            .swap(&record_key(), at.generation, pending.as_bytes())
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert!(matches!(
        land(&w, &fourth, "S4", 3).unwrap(),
        Landed::Delta { .. }
    ));
    let (_, files) = files_of(&w);
    assert_eq!(files[1].1, "t=3", "the other blob is copied: {files:?}");
    assert_eq!(
        read(&*w.dst, &key_in(3, "_1.si")),
        read(&*w.src, &format!("{DIR}__b4"))
    );
}

/// Takes its term, but first lets a second member land the same delta at
/// another term: the first one's manifest swap then loses.
struct Racing<'w> {
    w: &'w World,
}

impl DeltaTerm for Racing<'_> {
    fn take(&self, _: u32) -> Result<u64, RestoreError> {
        assert_eq!(
            land(self.w, &self.w.second, "S2", 6).unwrap(),
            Landed::Delta { kept: 1, copied: 2 }
        );
        Ok(5)
    }
}

#[test]
fn two_members_landing_the_same_delta_end_in_one_manifest() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    assert_eq!(
        land_as(&w, &w.second, "S2", &Racing { w: &w }, &|| true).unwrap(),
        Landed::Already
    );
    let (term, _) = files_of(&w);
    assert_eq!(term, 6, "the second member's landing stands");
    let (_, generation) = manifest(&w);
    assert!(record(&w).contains(&format!("snapshot S2\nlanded {generation}\n")));
}
