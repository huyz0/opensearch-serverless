//! A replica's snapshot exported for a backup and a group seeded from it
//! (docs/specs/ebs-state-role AC-49).
// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::path::PathBuf;
use std::sync::Arc;

use oss_state::backup::{self, GENERATION_SHIFT, INDEX_SHIFT};
use oss_state::disk::Disk;
use oss_state::fsdisk::FsDisk;
use oss_state::host::{Host, Out, Settings};
use oss_state::snapshot;
use oss_state::{Config, Input, NodeId, Op, Query, Reply};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oss-state-backup-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn open(id: NodeId, voters: &[NodeId], disk: Arc<dyn Disk>) -> Host {
    let cfg = Config {
        seed: 3,
        ..Config::default()
    };
    Host::open(id, voters.to_vec(), cfg, Settings::default(), disk).unwrap()
}

// Ticks a one-voter group until it leads.
fn lead(h: &mut Host) {
    for _ in 0..200 {
        h.input(Input::Tick).unwrap();
        if h.raft().role() == oss_state::Role::Leader {
            return;
        }
    }
    panic!("never led");
}

fn ask(h: &mut Host, req: u64, input: impl FnOnce(u64) -> Input) -> Reply {
    for o in h.input(input(req)).unwrap() {
        if let Out::Reply { req: r, reply } = o
            && r == req
        {
            return reply;
        }
    }
    panic!("no reply to {req}");
}

fn create(h: &mut Host, req: u64, key: &str, value: &[u8]) {
    let op = Op::Create {
        key: key.into(),
        value: value.to_vec(),
        rand: req,
    };
    let reply = ask(h, req, |req| Input::Propose { req, op });
    assert!(matches!(reply, Reply::Swap(_)), "{reply:?}");
}

fn get(h: &mut Host, req: u64, key: &str) -> Option<(u64, Vec<u8>)> {
    let query = Query::Get { key: key.into() };
    match ask(h, req, |req| Input::Read { req, query }) {
        Reply::Value(v) => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_export_is_a_fresh_snapshot_only_when_something_applied_and_survives_a_prune() {
    let d = dir("export");
    let disk = FsDisk::open(&d).unwrap() as Arc<dyn Disk>;
    let mut h = open(0, &[0], disk);
    lead(&mut h);
    create(&mut h, 1, "a", b"1");
    let first = h.export().unwrap();
    assert_eq!(first.meta.index, h.raft().applied_index());
    assert!(first.len > 0);
    // Nothing applied since: the same file.
    let again = h.export().unwrap();
    assert_eq!(again.meta, first.meta);
    // A write, then an export: a new snapshot, and the old one's name is
    // pruned while its handle still reads.
    create(&mut h, 2, "b", b"2");
    let second = h.export().unwrap();
    assert!(second.meta.index > first.meta.index);
    assert!(!d.join(snapshot::name(first.meta.index)).exists());
    let old = snapshot::load_file(first.file.as_ref(), 1 << 20, 0).unwrap();
    assert_eq!(old.kv.len(), 1);
    let new = snapshot::load_file(second.file.as_ref(), 1 << 20, 0).unwrap();
    assert_eq!(new.kv.len(), 2);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_group_seeded_from_an_export_serves_its_registers_ahead_of_the_lost_cluster() {
    let d = dir("source");
    let disk = FsDisk::open(&d).unwrap() as Arc<dyn Disk>;
    let mut h = open(0, &[0], disk);
    lead(&mut h);
    create(&mut h, 1, "a", b"1");
    create(&mut h, 2, "b", b"22");
    let (ga, _) = get(&mut h, 3, "a").unwrap();
    let export = h.export().unwrap();
    let lost_term = h.raft().term();
    drop(h);

    // A file larger than the target's cap does not load: never seeded empty.
    assert!(snapshot::load_file(export.file.as_ref(), 4, GENERATION_SHIFT).is_none());
    let loaded = snapshot::load_file(export.file.as_ref(), 1 << 20, GENERATION_SHIFT).unwrap();
    let meta = backup::restored_meta(&loaded.meta, &[5]).unwrap();
    let mut kv = loaded.kv;
    backup::restore_epoch(&mut kv, meta.index);
    let t = dir("target");
    let target = FsDisk::open(&t).unwrap() as Arc<dyn Disk>;
    Host::seed_at(target.as_ref(), 5, meta.clone(), &kv).unwrap();
    let mut r = open(5, &[5], target);
    assert_eq!(r.raft().snapshot_index(), export.meta.index + INDEX_SHIFT);
    assert!(r.raft().term() >= lost_term + INDEX_SHIFT);
    lead(&mut r);
    assert_eq!(
        get(&mut r, 10, "a"),
        Some((ga + GENERATION_SHIFT, b"1".to_vec()))
    );
    assert_eq!(get(&mut r, 11, "b").unwrap().1, b"22".to_vec());
    // The old voter id is held and removed: never a member again.
    assert!(r.raft().members().removed.contains(&0));
    // A change-feed token from before the loss is too old.
    let query = Query::Changes {
        after: 3,
        prefix: String::new(),
        max: 10,
    };
    assert_eq!(
        ask(&mut r, 12, |req| Input::Read { req, query }),
        Reply::TooOld
    );
    // New writes go on from the raised generation.
    create(&mut r, 13, "c", b"3");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&t);
}

#[test]
fn a_seed_with_no_voters_or_index_zero_is_refused() {
    let t = dir("refused");
    let disk = FsDisk::open(&t).unwrap() as Arc<dyn Disk>;
    let kv = oss_state::Kv::new(1 << 20);
    let meta = snapshot::Meta {
        index: 0,
        term: 1,
        digest: 0,
        members: oss_state::members::Members::bootstrap(&[1]),
    };
    assert!(Host::seed_at(disk.as_ref(), 1, meta.clone(), &kv).is_err());
    let empty = snapshot::Meta {
        index: 4,
        members: oss_state::members::Members::default(),
        ..meta
    };
    assert!(Host::seed_at(disk.as_ref(), 1, empty, &kv).is_err());
    let _ = std::fs::remove_dir_all(&t);
}
