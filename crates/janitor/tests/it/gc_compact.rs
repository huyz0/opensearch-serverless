//! docs/specs/ebs-snapshots AC-11: a snapshot's compact blobs of a shard on
//! node disks are judged in every term, the live one included, by the
//! usual rules, and deleted only while the caller's fence is open; a
//! writer's blob in the live term is never judged, and without the fence
//! nothing changes.

// ARITH: times and counts here are test constants and small sums.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Mutex;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest};
use oss_janitor::JanitorError;
use oss_janitor::gc::{Collector, Config, Memory, Pinned, Pins, Sweep};

const BASE: &str = "d/";
const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};
const PATH: &str = "d/segments/logs#u1#0/";
const COMPACT: &str = "t=2/_0-a~0123456789abcdef0123456789abcdef.seg";
const OLDER_COMPACT: &str = "t=1/_0~0123456789abcdef0123456789abcdee.seg";
const WRITERS: &str = "t=2/_1-b.seg";

struct Held(Mutex<Pinned>);

impl Pins for Held {
    fn pinned(&self, _: &ShardRef<'_>) -> Result<Pinned, JanitorError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Rig {
    store: Emulator,
    pins: Held,
    memory: Memory,
    seq: u64,
}

impl Rig {
    /// A shard at term 2 whose commit names `_2.cfs` in the live term, with
    /// a compact blob in the live term and one in term 1, and a writer's
    /// blob in the live term no commit names yet.
    fn new() -> Self {
        let rig = Self {
            store: Emulator::new(64 << 20, 1),
            pins: Held(Mutex::new(Pinned::Blobs(Vec::new()))),
            memory: Memory::new(),
            seq: 0,
        };
        for rest in [COMPACT, OLDER_COMPACT, WRITERS, "t=2/_2.cfs"] {
            rig.store
                .put(
                    &format!("{PATH}{rest}"),
                    &mut SliceSource::new(b"bytes"),
                    &mut [0u8; 64],
                )
                .unwrap();
        }
        let entries = [ManifestEntry {
            name: "_2.cfs",
            location: FileLocation::Whole { term_dir: "t=2" }.encode(),
            length: 5,
        }];
        let value = encode_manifest(2, Some("n1"), &entries, -1, -1).unwrap();
        rig.store
            .create_register(&format!("{PATH}manifest"), &value)
            .unwrap();
        rig
    }

    /// One sweep under a newer pin snapshot, the fence answering `open`
    /// (none at all when `None`).
    fn sweep(&mut self, open: Option<bool>) -> Sweep {
        self.sweep_within(open, 0)
    }

    /// As [`Rig::sweep`], judging from the last listing for `relist` ms.
    fn sweep_within(&mut self, open: Option<bool>, relist: i64) -> Sweep {
        self.seq += 1;
        let clock = || 1_000;
        let config = Config {
            dry_run: false,
            minimum_unreferenced_millis: 0,
            max_watched: 100,
            max_pinned: 100,
            relist_after_millis: relist,
        };
        let fence = move || open.unwrap_or(false);
        let collector =
            Collector::new(&self.store, BASE, &self.pins, &clock, config).under_snapshot(self.seq);
        let collector = match open {
            Some(_) => collector.with_compact_fence(&fence),
            None => collector,
        };
        collector
            .sweep(SHARD, &mut self.memory, &mut vec![0u8; 1 << 16])
            .unwrap()
    }

    fn exists(&self, rest: &str) -> bool {
        self.store.head(&format!("{PATH}{rest}")).unwrap().is_some()
    }
}

#[test]
fn compact_blobs_of_any_term_go_after_two_sightings_while_the_fence_is_open() {
    let mut rig = Rig::new();
    let first = rig.sweep(Some(true));
    assert!(first.deleted.is_empty(), "seen once: {first:?}");
    assert_eq!(first.watching, 2, "the two compact blobs, not the writer's");
    let second = rig.sweep(Some(true));
    let mut deleted = second.deleted.clone();
    deleted.sort();
    assert_eq!(
        deleted,
        [format!("{PATH}{OLDER_COMPACT}"), format!("{PATH}{COMPACT}")]
    );
    assert!(
        rig.exists(WRITERS),
        "a writer's live-term blob is never judged"
    );
    assert!(rig.exists("t=2/_2.cfs"));
    assert_eq!(
        rig.store.meter().count(S3Op::List),
        2,
        "one listing a sweep"
    );
}

#[test]
fn a_shut_fence_keeps_compact_blobs_watched_until_it_opens() {
    let mut rig = Rig::new();
    rig.sweep(Some(false));
    let shut = rig.sweep(Some(false));
    assert!(shut.deleted.is_empty(), "{shut:?}");
    assert_eq!(shut.watching, 2);
    assert!(rig.exists(COMPACT) && rig.exists(OLDER_COMPACT));
    let open = rig.sweep(Some(true));
    assert_eq!(open.deleted.len(), 2, "{open:?}");
}

#[test]
fn a_pinned_shard_keeps_its_compact_blobs() {
    let mut rig = Rig::new();
    rig.sweep(Some(true));
    *rig.pins.0.lock().unwrap() = Pinned::Everything;
    assert!(rig.sweep(Some(true)).deleted.is_empty());
    assert!(rig.exists(COMPACT));
}

#[test]
fn without_a_fence_the_live_term_is_not_judged() {
    let mut rig = Rig::new();
    rig.sweep(None);
    let second = rig.sweep(None);
    assert!(rig.exists(COMPACT), "{second:?}");
    assert!(
        !rig.exists(OLDER_COMPACT),
        "an older term is judged as before"
    );
}

#[test]
fn a_compact_blob_a_pin_named_is_judged_from_the_last_listing_once_let_go() {
    let mut rig = Rig::new();
    *rig.pins.0.lock().unwrap() = Pinned::Blobs(vec![format!("{PATH}{COMPACT}")]);
    let listed = rig.sweep_within(Some(true), 3_600_000);
    assert!(listed.listed);
    assert_eq!(
        listed.watching, 1,
        "only the older compact blob: {listed:?}"
    );
    *rig.pins.0.lock().unwrap() = Pinned::Blobs(Vec::new());
    let scoped = rig.sweep_within(Some(true), 3_600_000);
    assert!(!scoped.listed);
    assert_eq!(
        scoped.watching, 1,
        "the live-term one, now watched: {scoped:?}"
    );
    assert!(scoped.deleted.iter().any(|k| k.ends_with(OLDER_COMPACT)));
}
