//! docs/specs/ebs-snapshots AC-3 and AC-7 over compact blobs: a take
//! after a later commit puts only what it adds, an object of another
//! length at a compact key fails the take, and a retry after a failed PUT
//! puts only what is missing; bytes a footer does not match land nowhere
//! (AC-5).

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::Emulator;
use oss_blob::S3Op::{Head, Put};
use oss_blob::copy::lucene_file;
use oss_blob::state::{MemState, StateStore};
use oss_format::FileLocation;
use oss_format::ShardRef;
use oss_meta::{
    CopyBuffers, ExportError, ExportTarget, OnDisksError, OnDisksUpload, SnapshotTaker,
};

use crate::descriptors::counted;
use crate::descriptors::point_in_time::buf;
use crate::descriptors::snapshot_on_disks::{
    File, Holders, assert_restorable, compact_keys, count, lay_out, object, publish, rig, take,
};

#[test]
fn a_take_after_a_later_commit_puts_only_the_new_segment_and_commit_point() {
    let mut r = rig(Holders::default());
    let first = take(&r, u64::MAX).unwrap();
    // The writer's next commit: `_1`'s blob still carries `segments_2`,
    // which this commit no longer names; `_2` carries `segments_3`.
    let two: &'static [File] = Box::leak(Box::new([
        ("_2.cfs", lucene_file(&[5_u8; 1_500])),
        ("segments_3", lucene_file(&[6_u8; 95])),
    ]));
    let mut later = Vec::new();
    lay_out(&r.holders, "_2-c.seg", two, &mut later);
    let mut entries: Vec<_> = r
        .entries
        .iter()
        .filter(|e| e.0 != "segments_2")
        .cloned()
        .collect();
    entries.extend(later.iter().cloned());
    publish(&*r.store, 3, &entries, &["h1", "h2"]);
    r.later = later;
    let (shard, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap());
    assert_eq!((count(&n, Head), count(&n, Put)), (4, 2), "{n:?}");
    assert_restorable(&r, &shard);
    // The earlier record still reads its own bytes.
    assert_restorable(&r, &first);
    let ones = |c: &oss_format::ShardCapture| {
        c.files
            .iter()
            .find(|f| f.0 == "_1.cfs")
            .map(|f| f.1.clone())
    };
    assert_eq!(ones(&first), ones(&shard), "one compact blob for `_1`");
}

#[test]
fn a_failed_put_fails_the_take_and_a_retry_puts_only_what_is_missing() {
    let r = rig(Holders::default());
    r.store.fail_next(Put, 1);
    assert!(matches!(take(&r, u64::MAX), Err(OnDisksError::Meta(_))));
    take(&r, u64::MAX).unwrap();
    let keys = compact_keys(&r);
    r.store.delete(&keys[1]).unwrap();
    let (shard, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap());
    assert_eq!((count(&n, Head), count(&n, Put)), (3, 1), "{n:?}");
    assert_restorable(&r, &shard);
}

#[test]
fn an_object_of_another_length_at_a_compact_key_fails_the_take() {
    let r = rig(Holders::default());
    let keys = compact_keys(&r);
    r.store
        .put(
            &keys[0],
            &mut oss_blob::SliceSource::new(b"other"),
            &mut buf(),
        )
        .unwrap();
    let (e, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Corrupt(ref w) if w.contains("holds 5 bytes")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
}

#[test]
fn bytes_a_footer_does_not_match_fail_the_take_and_nothing_is_put() {
    let r = rig(Holders::default());
    *r.holders.flip.lock().unwrap() = Some(
        r.holders
            .blobs
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .len() as u64
            - 20,
    );
    let e = take(&r, u64::MAX).unwrap_err();
    assert!(matches!(e, OnDisksError::Corrupt(_)), "{e}");
    for key in compact_keys(&r) {
        assert_eq!(object(&r.store, &key), None, "nothing landed: {key}");
    }
}

#[test]
fn a_compact_key_names_its_writer_s_blob_and_each_file_s_offset_and_length() {
    let r = rig(Holders::default());
    let keys = compact_keys(&r);
    assert_eq!(compact_keys(&r), keys, "the same files give the same keys");
    // `_1.cfs` moved by one byte, grown by one byte, or in another blob:
    // each gives `_1`'s part another key, and leaves `_0`'s.
    let ones = keys.iter().filter(|k| k.contains("/_1-b~")).count();
    assert_eq!(ones, 2, "{keys:?}");
    for change in 0..3 {
        let entries: Vec<_> = r
            .entries
            .iter()
            .map(|(n, l, len)| match FileLocation::parse(l).unwrap() {
                FileLocation::OnDisks {
                    term_dir,
                    blob,
                    offset,
                    length,
                } if n == "_1.cfs" => {
                    let (blob, offset, length) = match change {
                        0 => (blob, offset + 1, length),
                        1 => (blob, offset, length + 1),
                        _ => ("_1-z.seg", offset, length),
                    };
                    let l = FileLocation::OnDisks {
                        term_dir,
                        blob,
                        offset,
                        length,
                    };
                    (n.clone(), l.encode(), length)
                }
                _ => (n.clone(), l.clone(), *len),
            })
            .collect();
        publish(&*r.store, 3, &entries, &["h1"]);
        let changed = compact_keys(&r);
        let common = keys.iter().filter(|k| changed.contains(k)).count();
        assert_eq!(
            common,
            keys.len() - 1,
            "change {change}: {keys:?} {changed:?}"
        );
    }
}

#[test]
fn an_export_from_holders_names_the_commit_s_holders_and_refuses_none_reached() {
    let r = rig(Holders {
        unreached: true,
        ..Holders::default()
    });
    let described = r
        .taker
        .describe_with(&r.d, "logs", &mut buf(), true)
        .unwrap();
    let (capture, nodes) = r
        .taker
        .capture_shard_held(&described, 0, &mut buf())
        .unwrap();
    assert_eq!(nodes, ["h1", "h2", "w1"], "holders, then the writer");
    assert_eq!(capture.files.len(), r.entries.len());
    let target = Emulator::new(1 << 20, 1);
    let to = ExportTarget {
        store: &target,
        prefix: "",
    };
    let (mut a, mut b) = (vec![0_u8; 4096], vec![0_u8; 4096]);
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    for (named, words) in [(&nodes[..], "reaches none"), (&[][..], "names no node")] {
        let e = r
            .taker
            .export_shard_from_holders(
                &r.holders,
                named,
                at,
                &capture,
                &to,
                "id1",
                &mut CopyBuffers {
                    read: &mut a,
                    write: &mut b,
                },
            )
            .unwrap_err();
        assert!(
            matches!(e, ExportError::Unsupported(w) if w.contains(words)),
            "{e}"
        );
    }
    assert_eq!(target.meter().count(Put), 0);
}

#[test]
fn a_blob_found_present_and_deleted_meanwhile_is_put_again_on_the_recheck() {
    let r = rig(Holders::default());
    take(&r, u64::MAX).unwrap();
    let described = r
        .taker
        .describe_with(&r.d, "logs", &mut buf(), true)
        .unwrap();
    let (mut a, mut b) = (vec![0_u8; 4096], vec![0_u8; 1024]);
    let mut upload = OnDisksUpload::new(&r.holders, u64::MAX, (&mut a, &mut b));
    let shard = r
        .taker
        .capture_shard_on_disks(&described, 0, &mut buf(), &mut upload)
        .unwrap();
    assert!(upload.reused_any(), "the second take found every blob");
    // A janitor that read its pins before this take's marker deletes one.
    let keys = compact_keys(&r);
    r.store.delete(&keys[0]).unwrap();
    let (_, n) = counted(r.store.meter(), || upload.recheck(&*r.store).unwrap());
    assert_eq!((count(&n, Head), count(&n, Put)), (3, 1), "{n:?}");
    assert_eq!(upload.uploaded().rechecked, 3);
    assert!(!upload.reused_any());
    assert_restorable(&r, &shard);
}

#[test]
fn a_take_reads_the_commit_where_the_shards_registers_are_held() {
    let mut r = rig(Holders::default());
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key(crate::descriptors::BASE)
    .unwrap();
    let mut b = vec![0_u8; 64 << 10];
    let read = r.store.read_register(&key, &mut b).unwrap().unwrap();
    let value = b[..read.len].to_vec();
    assert!(r.store.delete_register(&key, read.generation).unwrap());
    let held: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    held.create(&key, &value).unwrap();
    let store: Arc<dyn BlobStore> = r.store.clone();
    r.taker = SnapshotTaker::new(store, crate::descriptors::BASE).with_state(held);
    take(&r, u64::MAX).unwrap();
    let described = r
        .taker
        .describe_with(&r.d, "logs", &mut buf(), true)
        .unwrap();
    let (capture, _) = r
        .taker
        .capture_shard_held(&described, 0, &mut buf())
        .unwrap();
    assert_eq!(capture.files.len(), r.entries.len());
}
