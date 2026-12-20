//! Snapshot files on the simulated disk (docs/specs/ebs-state-role AC-16).

use oss_state::Op;
use oss_state::disk::Disk;
use oss_state::kv::Kv;
use oss_state::sim::SimDisk;
use oss_state::snapshot::{self, Meta};

fn kv_of(n: u64) -> Kv {
    let mut kv = Kv::new(1 << 24);
    for i in 0..n {
        kv.apply(&Op::Create {
            key: format!("key-{i:05}"),
            value: vec![i as u8; 700],
            rand: i,
        });
    }
    kv
}

fn meta(index: u64) -> Meta {
    Meta {
        index,
        term: 3,
        digest: 99,
        members: oss_state::members::Members::bootstrap(&[1, 2, 3]),
    }
}

#[test]
fn a_snapshot_reads_back_with_every_register() {
    let disk = SimDisk::new(1);
    let kv = kv_of(3_000);
    snapshot::write(disk.as_ref(), meta(40), &kv, true).unwrap();
    let loaded = snapshot::load_newest(disk.as_ref(), 1 << 24)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.meta, meta(40));
    assert_eq!(loaded.kv.fingerprint(), kv.fingerprint());
    assert_eq!(loaded.kv.len(), 3_000);
}

#[test]
fn a_file_without_its_trailer_is_not_a_snapshot() {
    let disk = SimDisk::new(2);
    snapshot::write(disk.as_ref(), meta(10), &kv_of(20), true).unwrap();
    let full = disk.sizes()[&snapshot::name(10)];
    // The newer file lost its tail: the older one is the newest snapshot.
    snapshot::write(disk.as_ref(), meta(20), &kv_of(30), true).unwrap();
    disk.open(&snapshot::name(20), false)
        .unwrap()
        .truncate(full as u64 / 2)
        .unwrap();
    let loaded = snapshot::load_newest(disk.as_ref(), 1 << 24)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.meta.index, 10);
    // A planted fault that trusts it loads a partial state.
    let torn = snapshot::load_with(disk.as_ref(), 1 << 24, false)
        .unwrap()
        .unwrap();
    assert_eq!(torn.meta.index, 20);
    assert!(torn.kv.len() < 30);
    // Empty, garbage and oversized files are ignored too.
    let f = disk.open(&snapshot::name(30), true).unwrap();
    f.append(b"garbage that is not a frame").unwrap();
    assert_eq!(
        snapshot::load_newest(disk.as_ref(), 1 << 24)
            .unwrap()
            .unwrap()
            .meta
            .index,
        10
    );
    assert!(snapshot::load_newest(disk.as_ref(), 10).unwrap().is_none());
}

#[test]
fn pieces_copy_a_snapshot_and_a_gap_is_refused() {
    let from = SimDisk::new(3);
    let to = SimDisk::new(4);
    snapshot::write(from.as_ref(), meta(7), &kv_of(100), true).unwrap();
    let mut offset = 0;
    loop {
        let (data, done) = snapshot::read_chunk(from.as_ref(), 7, offset, 4_096).unwrap();
        assert!(data.len() <= 4_096);
        snapshot::write_chunk(to.as_ref(), 7, offset, &data).unwrap();
        offset += data.len() as u64;
        if done {
            break;
        }
    }
    let got = snapshot::finish(to.as_ref(), 7, 1 << 24).unwrap().unwrap();
    assert_eq!(got.kv.fingerprint(), kv_of(100).fingerprint());
    // A piece that does not continue the file is refused, and offset 0
    // starts the file afresh.
    assert!(snapshot::write_chunk(to.as_ref(), 7, 5, b"x").is_err());
    snapshot::write_chunk(to.as_ref(), 7, 0, b"fresh").unwrap();
    assert!(snapshot::finish(to.as_ref(), 7, 1 << 24).unwrap().is_none());
    assert!(snapshot::read_chunk(from.as_ref(), 8, 0, 10).is_err());
}

#[test]
fn pruning_keeps_the_named_snapshot_and_newer() {
    let disk = SimDisk::new(5);
    for i in [5, 10, 15] {
        snapshot::write(disk.as_ref(), meta(i), &kv_of(3), false).unwrap();
    }
    snapshot::make_durable(disk.as_ref(), 10).unwrap();
    snapshot::prune(disk.as_ref(), 10).unwrap();
    let names: Vec<String> = disk.names().unwrap();
    assert_eq!(names, vec![snapshot::name(10), snapshot::name(15)]);
}
