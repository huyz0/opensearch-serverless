//! A group near the 1 GiB group cap backed up and restored through the real
//! upload and restore code on an fs store: time and peak memory of each
//! step. A measurement, run by hand in release:
//! `cargo test --release -p oss-node --features reader,writer,coordinator
//! --lib group_near_the_cap -- --ignored --nocapture`, and its RustFS twin
//! with `RUSTFS_BIN` naming the vendor binary (the S3 client streaming a
//! 1 GiB object both ways, which the fs store does not exercise).

use std::sync::Arc;
use std::time::Instant;

use oss_blob::{BlobStore, FsStore, SliceSource};
use oss_state::backup::{self as sets, Manifest};
use oss_state::fsdisk::FsDisk;
use oss_state::host::{Host, Out, Settings};
use oss_state::kv::Kv;
use oss_state::{Config, Input, Op, Query, Reply, Role};

use super::super::Target;
use super::upload;

const VALUE: usize = 256 << 10;

// Peak resident memory since the last reset, in MiB; resets it.
fn peak_mib() -> u64 {
    let status = crate::proc_stats::read_small("/proc/self/status");
    let kib = status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .unwrap_or(0);
    let _ = std::fs::write("/proc/self/clear_refs", "5");
    kib / 1024
}

fn host(dir: &std::path::Path) -> Host {
    let cfg = Config {
        seed: 3,
        ..Config::default()
    };
    let disk = FsDisk::open(dir).unwrap();
    let mut h = Host::open(1, vec![1], cfg, Settings::default(), disk).unwrap();
    for _ in 0..400 {
        h.input(Input::Tick).unwrap();
        if h.raft().role() == Role::Leader {
            return h;
        }
    }
    panic!("never led");
}

fn propose(h: &mut Host, req: u64, op: Op) -> Reply {
    h.input(Input::Propose { req, op })
        .unwrap()
        .into_iter()
        .find_map(|o| match o {
            Out::Reply { req: r, reply } if r == req => Some(reply),
            _ => None,
        })
        .expect("a reply")
}

#[path = "../../../tests/server/rustfs_rig.rs"]
mod rustfs_rig;

#[test]
#[ignore = "measurement: about 1 GiB on disk and 1 GiB of memory"]
fn group_near_the_cap_backs_up_and_restores() {
    let base = std::env::temp_dir().join(format!("oss-state-scale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(base.join("bucket")).unwrap());
    measure(&base, store, "fs");
}

#[test]
#[ignore = "twin: run by hand with RUSTFS_BIN"]
fn group_near_the_cap_backs_up_and_restores_on_rustfs() {
    let Some((_server, endpoint)) = rustfs_rig::start("state-scale") else {
        println!("skipped: RUSTFS_BIN is not set");
        return;
    };
    let base = std::env::temp_dir().join(format!("oss-state-scale-s3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let store: Arc<dyn BlobStore> = Arc::new(
        oss_blob::S3Store::new(oss_blob::S3Config::new(
            &endpoint,
            "state-scale",
            "us-east-1",
            oss_blob::Credentials::new(rustfs_rig::RUSTFS_ACCESS, rustfs_rig::RUSTFS_SECRET),
        ))
        .unwrap(),
    );
    measure(&base, store, "rustfs");
}

// Seeds a group at the cap, backs it up to `store` and restores it.
fn measure(base: &std::path::Path, store: Arc<dyn BlobStore>, on: &str) {
    let keys = Config::default()
        .max_bytes
        .saturating_sub(16 << 20)
        .checked_div(VALUE.saturating_add(16))
        .unwrap_or(0);
    let mut kv = Kv::new(Config::default().max_bytes);
    let value = vec![7u8; VALUE];
    for i in 0..keys {
        assert!(kv.load(&format!("k/{i:08}"), 1, &value));
    }
    let bytes = kv.bytes();
    let (data_dir, root_dir) = (base.join("data"), base.join("root"));
    Host::seed(FsDisk::open(&data_dir).unwrap().as_ref(), 1, &[1], &kv).unwrap();
    drop(kv);
    Host::seed(
        FsDisk::open(&root_dir).unwrap().as_ref(),
        1,
        &[1],
        &Kv::new(1 << 20),
    )
    .unwrap();
    let target = Target::new(Arc::clone(&store), "bk");
    let _ = peak_mib();
    // Back up: one write past the seed, then a forced snapshot and upload.
    let mut entries = Vec::new();
    let t = Instant::now();
    let mut data = host(&data_dir);
    let open = t.elapsed();
    let op = Op::Create {
        key: "last".into(),
        value: b"v".to_vec(),
        rand: 9,
    };
    assert!(matches!(propose(&mut data, 1, op), Reply::Swap(_)));
    let t = Instant::now();
    let export = data.export().unwrap();
    let exported = t.elapsed();
    let t = Instant::now();
    let key = sets::object_key(2, &export.meta);
    entries.push(upload(&target, 2, key, &export).unwrap());
    let uploaded = t.elapsed();
    drop(export);
    drop(data);
    let backup_peak = peak_mib();
    let mut root = host(&root_dir);
    let export = root.export().unwrap();
    let key = sets::object_key(1, &export.meta);
    entries.insert(0, upload(&target, 1, key, &export).unwrap());
    drop((export, root));
    let manifest = Manifest {
        seq: 1,
        groups: entries,
    };
    let mut buf = vec![0u8; 64 << 10];
    store
        .put(
            &format!("bk/{}", sets::set_key(1)),
            &mut SliceSource::new(&manifest.encode()),
            &mut buf,
        )
        .unwrap();
    let len = manifest.groups[1].len;
    // Restore into a new voter, then open the restored group.
    let _ = peak_mib();
    let state = base.join("new").join("state");
    let t = Instant::now();
    let done = crate::state_role::restore(&target, 1, &state, 4, &[4], Config::default().max_bytes)
        .unwrap();
    let restored = t.elapsed();
    let restore_peak = peak_mib();
    assert_eq!(done.groups, [1, 2]);
    let t = Instant::now();
    let child = crate::state_role::ChildStarter::dir_of(&state, 2);
    let cfg = Config {
        seed: 3,
        ..Config::default()
    };
    let mut back = Host::open(
        4,
        vec![4],
        cfg,
        Settings::default(),
        FsDisk::open(&child).unwrap(),
    )
    .unwrap();
    let reopened = t.elapsed();
    let reopen_peak = peak_mib();
    let got = back.raft().kv().query(&Query::Get { key: "last".into() });
    assert!(
        matches!(got, Reply::Value(Some((g, _))) if g > 1 << 40),
        "{got:?}"
    );
    for _ in 0..400 {
        back.input(Input::Tick).unwrap();
    }
    assert_eq!(back.raft().role(), Role::Leader);
    println!(
        "{on}: group {keys} registers, {} MiB in memory, snapshot {} MiB",
        bytes >> 20,
        len >> 20
    );
    println!(
        "backup: open {open:.2?}, export {exported:.2?}, upload {uploaded:.2?}, peak {backup_peak} MiB"
    );
    println!("restore: {restored:.2?}, peak {restore_peak} MiB");
    println!("open restored: {reopened:.2?}, peak {reopen_peak} MiB");
    drop(back);
    let _ = std::fs::remove_dir_all(base);
}
