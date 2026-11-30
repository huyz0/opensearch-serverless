//! docs/specs/anomaly-detection AC-19: the checkpoint's marker fences its
//! writers, nothing lists, and a delete cannot be beaten.

use std::sync::Arc;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{Marker, checkpoint_chunk_key};
use oss_meta::{CheckpointStore, Written};

const T: &str = "tenant";
const D: &str = "detector";

fn rig() -> (Arc<Emulator>, CheckpointStore) {
    let emulator = Arc::new(Emulator::new(1 << 26, 7));
    let store = CheckpointStore::new(Arc::clone(&emulator) as Arc<dyn BlobStore>, "", "ad")
        .expect("a store");
    (emulator, store)
}

fn present(e: &Emulator, nonce: u64, index: usize) -> bool {
    let key = checkpoint_chunk_key("", "ad", T, D, nonce, index).unwrap();
    e.head(&key).unwrap().is_some()
}

fn applied(w: Written) -> u64 {
    match w {
        Written::Applied(g) => g,
        Written::Lost => panic!("lost"),
    }
}

#[test]
fn a_checkpoint_is_written_and_read_back_chunk_by_chunk() {
    let (_, store) = rig();
    let a = vec![1u8; 100];
    let b = vec![2u8; 7];
    let w = store
        .write(T, D, ABSENT_GENERATION, 10, "node-a", 1, &[&a, &b])
        .unwrap();
    let generation = applied(w);
    let loaded = store.read_marker(T, D).unwrap();
    assert_eq!(loaded.generation, generation);
    let Some(Marker::Live {
        last_fed_slot,
        node,
        chunks,
    }) = loaded.marker
    else {
        panic!("a live marker");
    };
    assert_eq!(
        (last_fed_slot, node.as_str(), chunks.len()),
        (10, "node-a", 2)
    );
    let mut buf = vec![0u8; 200];
    let n = store.read_chunk(T, D, chunks[0], 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], &a[..]);
    let n = store.read_chunk(T, D, chunks[1], 1, &mut buf).unwrap();
    assert_eq!(&buf[..n], &b[..]);
    let mut small = vec![0u8; 3];
    assert!(store.read_chunk(T, D, chunks[0], 0, &mut small).is_err());
}

#[test]
fn of_two_cold_starters_one_wins_and_the_other_leaves_no_chunks() {
    let (e, store) = rig();
    let first = store
        .write(T, D, ABSENT_GENERATION, 10, "a", 1, &[b"aaaa"])
        .unwrap();
    let second = store
        .write(T, D, ABSENT_GENERATION, 10, "b", 2, &[b"bbbb"])
        .unwrap();
    assert!(matches!(first, Written::Applied(_)));
    assert_eq!(second, Written::Lost);
    assert!(present(&e, 1, 0));
    assert!(!present(&e, 2, 0));
}

#[test]
fn a_win_deletes_the_chunks_it_replaced_and_a_loss_deletes_its_own() {
    let (e, store) = rig();
    let g1 = applied(
        store
            .write(T, D, ABSENT_GENERATION, 10, "a", 1, &[b"one", b"two"])
            .unwrap(),
    );
    let g2 = applied(store.write(T, D, g1, 20, "a", 2, &[b"three"]).unwrap());
    assert!(!present(&e, 1, 0) && !present(&e, 1, 1));
    assert!(present(&e, 2, 0));
    // A writer that loaded the first marker and is late.
    assert_eq!(
        store.write(T, D, g1, 30, "b", 3, &[b"late"]).unwrap(),
        Written::Lost
    );
    assert!(!present(&e, 3, 0));
    assert!(present(&e, 2, 0));
    assert_ne!(g1, g2);
}

#[test]
fn a_writer_cannot_roll_a_newer_checkpoint_back() {
    let (e, store) = rig();
    let g1 = applied(
        store
            .write(T, D, ABSENT_GENERATION, 10, "a", 1, &[b"x"])
            .unwrap(),
    );
    // The new owner wrote slot 20 over the marker the old owner loaded.
    applied(store.write(T, D, g1, 20, "b", 2, &[b"y"]).unwrap());
    let before = e.meter().count(S3Op::Put);
    // The paused old owner, at slot 15: refused by the re-read, no swap.
    assert_eq!(
        store.write(T, D, g1, 15, "a", 3, &[b"z"]).unwrap(),
        Written::Lost
    );
    // Its one chunk PUT, and no marker write.
    assert_eq!(e.meter().count(S3Op::Put), before + 1);
    // Even a writer holding the current marker cannot go back in slots.
    let now = store.read_marker(T, D).unwrap().generation;
    assert_eq!(
        store.write(T, D, now, 20, "b", 4, &[b"w"]).unwrap(),
        Written::Lost
    );
}

#[test]
fn a_delete_cannot_be_beaten_by_a_later_create_or_swap() {
    let (e, store) = rig();
    let g1 = applied(
        store
            .write(T, D, ABSENT_GENERATION, 10, "a", 1, &[b"x"])
            .unwrap(),
    );
    store.delete(T, D).unwrap();
    assert!(!present(&e, 1, 0));
    assert_eq!(
        store.read_marker(T, D).unwrap().marker,
        Some(Marker::Tombstone)
    );
    assert_eq!(
        store.write(T, D, g1, 99, "a", 2, &[b"y"]).unwrap(),
        Written::Lost
    );
    assert_eq!(
        store
            .write(T, D, ABSENT_GENERATION, 99, "b", 3, &[b"y"])
            .unwrap(),
        Written::Lost
    );
    assert!(!present(&e, 2, 0) && !present(&e, 3, 0));
    // Deleting twice is safe and writes nothing; deleting what never existed
    // leaves a tombstone.
    let puts = e.meter().count(S3Op::Put);
    store.delete(T, D).unwrap();
    assert_eq!(e.meter().count(S3Op::Put), puts);
    store.delete(T, "other").unwrap();
    assert_eq!(
        store.read_marker(T, "other").unwrap().marker,
        Some(Marker::Tombstone)
    );
}

#[test]
fn what_cannot_be_written_is_refused_before_anything_is_sent() {
    let (e, store) = rig();
    let nine: Vec<&[u8]> = vec![b"x"; 9];
    assert!(
        store
            .write(T, D, ABSENT_GENERATION, 1, "a", 1, &nine)
            .is_err()
    );
    assert!(
        store
            .write(T, D, ABSENT_GENERATION, 1, &"n".repeat(65), 1, &[b"x"])
            .is_err()
    );
    assert!(
        store
            .write(T, "a/b", ABSENT_GENERATION, 1, "a", 1, &[b"x"])
            .is_err()
    );
    assert_eq!(e.meter().count(S3Op::Put), 0);
}

#[test]
fn nothing_here_lists() {
    let (e, store) = rig();
    let g = applied(
        store
            .write(T, D, ABSENT_GENERATION, 1, "a", 1, &[b"x"])
            .unwrap(),
    );
    applied(store.write(T, D, g, 2, "a", 2, &[b"y"]).unwrap());
    store.delete(T, D).unwrap();
    assert_eq!(e.meter().count(S3Op::List), 0);
}

#[test]
fn a_writer_that_loaded_a_marker_that_is_gone_is_refused() {
    let (e, store) = rig();
    assert_eq!(
        store.write(T, D, 12_345, 10, "a", 1, &[b"x"]).unwrap(),
        Written::Lost
    );
    assert!(!present(&e, 1, 0));
    assert_eq!(store.read_marker(T, D).unwrap().marker, None);
}

#[test]
fn a_chunk_that_is_not_the_length_its_marker_says_is_refused() {
    let (_, store) = rig();
    store
        .write(T, D, ABSENT_GENERATION, 10, "a", 1, &[&[7u8; 100]])
        .unwrap();
    let mut buf = vec![0u8; 200];
    let real = oss_format::ChunkRef { nonce: 1, len: 100 };
    assert_eq!(store.read_chunk(T, D, real, 0, &mut buf).unwrap(), 100);
    let long = oss_format::ChunkRef { nonce: 1, len: 101 };
    assert!(store.read_chunk(T, D, long, 0, &mut buf).is_err());
    let short = oss_format::ChunkRef { nonce: 1, len: 99 };
    assert!(store.read_chunk(T, D, short, 0, &mut buf).is_err());
    let missing = oss_format::ChunkRef { nonce: 9, len: 100 };
    assert!(store.read_chunk(T, D, missing, 0, &mut buf).is_err());
}
