//! docs/specs/ebs-drain AC-10 and AC-11: the drain's real seams over the
//! in-process S3 emulator.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_blob::state::BlobState;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::holdings::Holdings;
use oss_format::{FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest};
use oss_meta::{DeleteMode, DescriptorStore};

use super::*;
use crate::ebs_drain::{DrainCommits, HoldingsRecord};

fn store() -> Arc<Emulator> {
    Arc::new(Emulator::new(64 << 20, 7))
}

fn descriptors(s3: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(s3) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Tombstone,
    )
    .expect("descriptors")
}

fn create(s3: &Arc<Emulator>, record: &IndexRecord<'_>) {
    descriptors(s3)
        .create(record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
}

fn register(s3: &Arc<Emulator>, uuid: &str, shard: u32, value: &[u8]) {
    let at = ShardRef {
        index: "logs",
        uuid,
        shard,
    };
    s3.create_register(&at.manifest_key("").expect("key"), value)
        .expect("published");
}

fn manifest(names: &[&str]) -> Vec<u8> {
    let entries: Vec<ManifestEntry<'_>> = names
        .iter()
        .map(|name| ManifestEntry {
            name,
            location: FileLocation::Whole { term_dir: "t=3" }.encode(),
            length: 10,
        })
        .collect();
    encode_manifest(3, Some("w"), &entries, -1, -1).expect("manifest")
}

fn commits(s3: &Arc<Emulator>) -> DrainCommits {
    DrainCommits::new(descriptors(s3), "")
}

// docs/specs/ebs-drain AC-11
#[test]
fn ac11_a_look_reads_the_descriptor_and_the_register_and_tells_the_cases_apart() {
    let s3 = store();
    let look = |uuid: &str, shard: u32| commits(&s3).look("logs", uuid, shard);
    assert_eq!(look("u1", 0), Look::Gone, "no index");
    create(&s3, &IndexRecord::new("logs", "u1", 2));
    assert_eq!(look("u1", 2), Look::Gone, "a shard the index lacks");
    // docs/specs/ebs-open-items AC-1: nothing published yet is a commit
    // at the absent generation with no files, not a gone shard.
    assert_eq!(
        look("u1", 0),
        Look::Commit {
            term: 0,
            generation: 0,
            files: Arc::from(Vec::new()),
            on_disks: None,
        },
        "no register"
    );
    register(&s3, "u1", 0, &manifest(&["_1.si", "_0.si"]));
    // An old index's register under its own uuid: the name is another
    // index now, so the shard is gone.
    register(&s3, "u0", 0, &manifest(&["_0.si"]));
    assert_eq!(look("u0", 0), Look::Gone, "the name is another index now");
    let before = s3.meter().count(S3Op::Get);
    let Look::Commit {
        term,
        generation,
        files,
        ..
    } = look("u1", 0)
    else {
        panic!("a commit");
    };
    assert_eq!(
        s3.meter().count(S3Op::Get) - before,
        2,
        "a descriptor and a register"
    );
    assert_eq!(s3.meter().count(S3Op::List), 0);
    assert_eq!(term, 3);
    assert!(generation > 0);
    let names: Vec<&str> = files.iter().map(|f| f.key.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "sorted");
    assert_eq!(files.len(), 2);
    assert!(files.iter().all(|f| f.len == 10 && f.key.contains("u1")));
    register(&s3, "u1", 1, b"not a manifest");
    assert_eq!(look("u1", 1), Look::Wait(Waiting::Error));

    // A bucket member waits; a restoring index waits.
    let s3 = store();
    let look = |uuid: &str| commits(&s3).look("logs", uuid, 0);
    create(
        &s3,
        &IndexRecord {
            bucket: Some("b1".into()),
            ..IndexRecord::new("logs", "u1", 1)
        },
    );
    assert_eq!(look("u1"), Look::Wait(Waiting::Bucket));
    let s3 = store();
    let look = |uuid: &str| commits(&s3).look("logs", uuid, 0);
    let settings = oss_format::mark_restoring(None).expect("mark");
    create(
        &s3,
        &IndexRecord {
            settings: &settings,
            ..IndexRecord::new("logs", "u1", 1)
        },
    );
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    assert_eq!(look("u1"), Look::Wait(Waiting::Restoring));
}

// docs/specs/ebs-drain AC-10
#[test]
fn ac10_the_record_loses_what_the_drain_let_go_and_keeps_the_rest() {
    let s3 = store();
    let state = Arc::new(BlobState::new(Arc::clone(&s3) as Arc<dyn BlobStore>));
    let holdings = Holdings::claim(state.clone(), "", "n1", "e1").expect("claimed");
    holdings
        .apply(&["u1/0", "u2/0", "u3/1"], &[])
        .expect("added");
    let record = HoldingsRecord(Arc::new(holdings));
    assert!(record.reconcile(&["u1/0".to_owned(), "u3/1".to_owned()]));
    let mut left = Vec::new();
    Holdings::read(&*state, "", "n1", &mut |name| left.push(name.to_owned())).expect("read");
    assert_eq!(left, ["u2/0"]);
    // Another process took the record: nothing to remove here.
    let newer = Holdings::claim(state.clone(), "", "n1", "e2").expect("claimed again");
    newer
        .apply(&["u2/0", "u4/0"], &[])
        .expect("the new owner writes");
    assert!(record.reconcile(&["u2/0".to_owned()]), "fenced: done");
    let mut left = Vec::new();
    Holdings::read(&*state, "", "n1", &mut |name| left.push(name.to_owned())).expect("read");
    left.sort();
    assert_eq!(left, ["u2/0", "u4/0"], "the new owner's names stay");
}

/// A layout of `declared` units with unit 0's split pending, as written.
fn pending_layout(declared: u32) -> (Vec<u8>, oss_cluster::routing::Split) {
    use oss_cluster::routing::UnitLayout;
    let layout = UnitLayout::initial(oss_format::ShardMode::Adaptive, declared).expect("layout");
    let split = layout.plan_split(0).expect("split");
    let pending = layout.with_pending(split).expect("pending");
    let mut buf = vec![0u8; 1 << 16];
    let len = pending.to_record().write(&mut buf).expect("written");
    buf.truncate(len);
    (buf, split)
}

// docs/specs/ebs-drain AC-11
#[test]
fn ac11_a_split_under_way_keeps_its_halves_and_an_unreadable_layout_waits() {
    let s3 = store();
    let (layout, split) = pending_layout(2);
    create(
        &s3,
        &IndexRecord {
            unit_layout: Some(&layout),
            ..IndexRecord::new("logs", "u1", 2)
        },
    );
    for half in [split.left.id, split.right.id] {
        register(&s3, "u1", half, &manifest(&["_0.si"]));
        assert!(
            matches!(commits(&s3).look("logs", "u1", half), Look::Commit { .. }),
            "half {half}"
        );
    }
    // The unit being split is still live; an id past every unit is gone.
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    assert!(matches!(
        commits(&s3).look("logs", "u1", 0),
        Look::Commit { .. }
    ));
    assert_eq!(commits(&s3).look("logs", "u1", 900), Look::Gone);

    let s3 = store();
    create(
        &s3,
        &IndexRecord {
            unit_layout: Some(b"{}"),
            ..IndexRecord::new("logs", "u1", 2)
        },
    );
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    assert_eq!(
        commits(&s3).look("logs", "u1", 0),
        Look::Wait(Waiting::Error),
        "a layout this node cannot read says nothing"
    );
}

// docs/specs/ebs-drain AC-11
#[test]
fn ac11_the_extents_are_the_writers_and_the_key_is_the_registers() {
    let s3 = store();
    create(&s3, &IndexRecord::new("logs", "u1", 1));
    let names = ["_2.cfs", "_0.si", "_1.si"];
    register(&s3, "u1", 0, &manifest(&names));
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    let generation = s3
        .read_register(&at.manifest_key("").expect("key"), &mut vec![0u8; 1 << 16])
        .expect("read")
        .expect("present")
        .generation;
    let entries: Vec<ManifestEntry<'_>> = names
        .iter()
        .map(|name| ManifestEntry {
            name,
            location: FileLocation::Whole { term_dir: "t=3" }.encode(),
            length: 10,
        })
        .collect();
    let writers = crate::copy_gate::plan::resolve("", &at, &entries).expect("resolved");
    assert_eq!(
        commits(&s3).look("logs", "u1", 0),
        Look::Commit {
            term: 3,
            generation,
            files: writers,
            on_disks: None,
        }
    );
}

// docs/specs/ebs-settings AC-10
#[test]
fn a_look_notes_the_count_its_index_sets_with_no_other_request() {
    let s3 = store();
    let drain = commits(&s3);
    let three = br#"{"index":{"serverless":{"copies":{"min":"3"}}}}"#;
    create(
        &s3,
        &IndexRecord {
            settings: three,
            ..IndexRecord::new("logs", "u1", 1)
        },
    );
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    assert_eq!(drain.copies_of("u1"), None, "nothing looked at yet");
    let before = s3.meter().count(S3Op::Get);
    assert!(matches!(drain.look("logs", "u1", 0), Look::Commit { .. }));
    assert_eq!(s3.meter().count(S3Op::Get) - before, 2, "no extra request");
    assert_eq!(drain.copies_of("u1"), Some(3));
    // Set out of bounds, or not at all: none.
    let s3 = store();
    let drain = commits(&s3);
    let flat = br#"{"index.serverless.copies.min":"9"}"#;
    create(
        &s3,
        &IndexRecord {
            settings: flat,
            ..IndexRecord::new("logs", "u1", 1)
        },
    );
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    drain.look("logs", "u1", 0);
    assert_eq!(drain.copies_of("u1"), None);
}

// docs/specs/ebs-repair-walk AC-8, AC-6
#[test]
fn a_walk_reads_one_descriptor_an_index_until_it_forgets() {
    let s3 = store();
    let walk = commits(&s3).caching();
    let slow = br#"{"index":{"unassigned":{"node_left":{"delayed_timeout":"5m"}}}}"#;
    create(
        &s3,
        &IndexRecord {
            settings: slow,
            ..IndexRecord::new("logs", "u1", 2)
        },
    );
    register(&s3, "u1", 0, &manifest(&["_0.si"]));
    register(&s3, "u1", 1, &manifest(&["_1.si"]));
    let gets = || s3.meter().count(S3Op::Get);
    let before = gets();
    assert_eq!(walk.index_facts("logs"), Ok((Some(300_000), false)));
    assert_eq!(gets() - before, 1, "the descriptor");
    for shard in [0, 1, 0, 1] {
        assert!(matches!(
            walk.look("logs", "u1", shard),
            Look::Commit { .. }
        ));
    }
    assert_eq!(gets() - before, 5, "a register read a look, no other");
    assert_eq!(walk.copies_of("u1"), None);
    walk.forget();
    assert!(matches!(walk.look("logs", "u1", 0), Look::Commit { .. }));
    assert_eq!(gets() - before, 7, "read again after forget");
    // A drain's reads keep nothing.
    let drain = commits(&s3);
    let before = gets();
    for _ in 0..2 {
        assert!(matches!(drain.look("logs", "u1", 0), Look::Commit { .. }));
    }
    assert_eq!(gets() - before, 4);
    assert_eq!(drain.index_facts("absent"), Ok((None, false)));
}

// docs/specs/ebs-repair-walk AC-7, AC-8
#[test]
fn the_start_check_finds_shards_of_gone_indices_with_one_read_an_index() {
    let s3 = store();
    create(&s3, &IndexRecord::new("logs", "u1", 2));
    create(&s3, &IndexRecord::new("old", "u4", 1));
    descriptors(&s3).delete("old").expect("tombstoned");
    let named = |shard: &str, index: Option<&str>| (shard.to_owned(), index.map(Arc::from));
    let held = [
        named("u1/0", Some("logs")),
        named("u1/1", Some("logs")),
        named("u1/7", Some("logs")),
        named("u2/0", Some("logs")),
        named("u3/0", Some("absent")),
        named("u3/1", Some("absent")),
        named("u4/0", Some("old")),
        named("u5/0", None),
    ];
    let before = s3.meter().count(S3Op::Get);
    let looks = commits(&s3).looks(&held);
    assert_eq!(looks.gone, ["u1/7", "u2/0", "u3/0", "u3/1", "u4/0"]);
    assert_eq!((looks.unnamed, looks.failed.len()), (1, 0));
    assert_eq!(s3.meter().count(S3Op::Get) - before, 3, "one read an index");
    assert_eq!(s3.meter().count(S3Op::List), 0);
}

// docs/specs/ebs-repair-walk AC-7, docs/specs/ebs-node-gc AC-8 and AC-10
#[test]
fn the_start_check_keeps_what_it_cannot_decide_or_an_index_still_uses() {
    let s3 = store();
    let (layout, split) = pending_layout(2);
    create(
        &s3,
        &IndexRecord {
            unit_layout: Some(&layout),
            ..IndexRecord::new("split", "u1", 2)
        },
    );
    create(
        &s3,
        &IndexRecord {
            unit_layout: Some(b"{}"),
            ..IndexRecord::new("broken", "u2", 2)
        },
    );
    create(
        &s3,
        &IndexRecord {
            bucket: Some("b1".into()),
            ..IndexRecord::new("bucketed", "u3", 1)
        },
    );
    create(
        &s3,
        &IndexRecord {
            settings: br#"{"index.restore.in_progress":"true"}"#,
            ..IndexRecord::new("restoring", "u4", 1)
        },
    );
    let named = |shard: String, index: &str| (shard, Some(Arc::from(index)));
    let held = [
        // Read first: its read fails.
        named("u9/0".to_owned(), "flaky"),
        named(format!("u1/{}", split.left.id), "split"),
        named(format!("u1/{}", split.right.id), "split"),
        named("u1/0".to_owned(), "split"),
        named("u1/900".to_owned(), "split"),
        named("u2/0".to_owned(), "broken"),
        named("u3/0".to_owned(), "bucketed"),
        named("u4/0".to_owned(), "restoring"),
    ];
    s3.fail_next(S3Op::Get, 1);
    let looks = commits(&s3).looks(&held);
    assert_eq!(
        looks.gone,
        ["u1/900"],
        "a failed read keeps its index's shards"
    );
    assert_eq!(looks.failed, ["u9/0"], "and says so");
    let gone = commits(&s3).looks(&held).gone;
    assert_eq!(gone, ["u9/0", "u1/900"], "read at the next start");
}

// docs/specs/ebs-accept EA-v (AC-7)
#[test]
fn a_look_at_an_index_on_node_disks_names_its_commits_holders_and_writer() {
    let s3 = store();
    let ebs = br#"{"index.serverless.storage.mode":"ebs"}"#;
    create(
        &s3,
        &IndexRecord {
            settings: ebs,
            ..IndexRecord::new("logs", "u1", 2)
        },
    );
    let named =
        oss_format::manifest_with_holders(&manifest(&["_0.si"]), &["h1", "h2"]).expect("holders");
    register(&s3, "u1", 0, &named);
    let drain = commits(&s3);
    let before = s3.meter().count(S3Op::Get);
    let Look::Commit { on_disks, .. } = drain.look("logs", "u1", 0) else {
        panic!("a commit");
    };
    let want = ["h1".to_owned(), "h2".to_owned(), "w".to_owned()];
    assert_eq!(on_disks.as_deref(), Some(&want[..]));
    assert_eq!(s3.meter().count(S3Op::Get) - before, 2, "no extra request");
    // Nothing published yet: still on node disks, naming no one.
    let Look::Commit { on_disks, .. } = drain.look("logs", "u1", 1) else {
        panic!("the absent register's commit");
    };
    assert_eq!(on_disks.as_deref(), Some(&[][..]));
}

// docs/specs/metadata-on-state AC-38: with the shards' registers held
// elsewhere, a look reads the commit there and nothing from the bucket.
#[test]
fn a_look_reads_the_commit_where_the_shards_registers_are_held() {
    let s3 = store();
    create(&s3, &IndexRecord::new("logs", "u1", 1));
    let held: Arc<dyn oss_blob::state::StateStore> =
        Arc::new(oss_blob::state::MemState::new(1 << 20));
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    let value = manifest(&["_0.si"]);
    held.create(&at.manifest_key("").expect("key"), &value)
        .expect("published");
    let commits = DrainCommits::new(descriptors(&s3).with_shard_registers(Arc::clone(&held)), "");
    let Look::Commit { term, files, .. } = commits.look("logs", "u1", 0) else {
        panic!("a commit");
    };
    assert_eq!((term, files.len()), (3, 1), "the held commit");
    let bucket_registers = s3.meter().count(S3Op::Get);
    let again = commits.look("logs", "u1", 0);
    assert!(matches!(again, Look::Commit { term: 3, .. }), "{again:?}");
    assert_eq!(
        s3.meter().count(S3Op::Get) - bucket_registers,
        1,
        "the descriptor only, not the register"
    );
}
