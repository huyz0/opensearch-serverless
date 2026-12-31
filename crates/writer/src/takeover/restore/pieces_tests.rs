//! Fanned restores against the in-process store: the same files as a serial
//! restore, one GET a part of a large file, helpers given back.

use std::collections::BTreeMap;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_blob::{Emulator, S3Op, SliceSource};
use oss_format::{FileLocation, ManifestEntry, encode_manifest};

use super::*;

/// `n` bytes of a pattern that differs at every offset a part could start.
fn bytes(n: usize, seed: u8) -> Vec<u8> {
    // ALLOC: test data.
    (0..n)
        .map(|i| u8::try_from(i % 251).unwrap_or(0) ^ seed)
        .collect()
}

fn member(name: &str, offset: u64, length: Option<u64>) -> Member {
    Member {
        // ALLOC: test data, one name.
        name: name.to_owned(),
        offset,
        length,
    }
}

const BIG: usize = (2 << 24) + 5;

/// Blob `one`: a small file, a file of two parts and a few bytes, a small
/// file; blob `two`: one small file.
fn world() -> (Emulator, Vec<u8>, Vec<u8>, BTreeMap<String, Vec<Member>>) {
    let st = Emulator::new(1 << 30, 3);
    let one = bytes(10 + BIG + 7, 1);
    let two = bytes(300, 2);
    let mut scratch = [0u8; 1 << 16];
    st.put("one", &mut SliceSource::new(&one), &mut scratch)
        .expect("put");
    st.put("two", &mut SliceSource::new(&two), &mut scratch)
        .expect("put");
    let big = u64::try_from(BIG).expect("fits");
    // ALLOC: test data.
    let mut blobs = BTreeMap::new();
    blobs.insert(
        "one".to_owned(),
        // ALLOC: test data.
        vec![
            member("_0.si", 0, Some(10)),
            member("_0.fdt", 10, Some(big)),
            member("_0.fdx", big.saturating_add(10), Some(7)),
        ],
    );
    // ALLOC: test data.
    blobs.insert("two".to_owned(), vec![member("_1.cfs", 0, None)]);
    (st, one, two, blobs)
}

fn read(dir: &ByteBuffersDirectory, name: &str) -> Vec<u8> {
    // ALLOC: test data.
    dir.open(name).expect("restored").to_vec()
}

#[test]
fn large_files_are_read_in_parts_and_the_rest_in_spans() {
    let (st, one, two, blobs) = world();
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    fanned(&st, blobs, &dir, &mut [0u8; 1 << 16], &fanout).expect("restored");
    assert_eq!(read(&dir, "_0.si"), one.get(..10).expect("head"));
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_0.fdx"), one.get(10 + BIG..).expect("tail"));
    assert_eq!(read(&dir, "_1.cfs"), two);
    // Three parts of the large file, a span before it and one after it (the
    // large file's bytes are never read twice), and `two` whole.
    assert_eq!(st.meter().count(S3Op::GetRange), 5);
    assert_eq!(st.meter().count(S3Op::Get), 1);
    assert_eq!(fanout.out(), 0, "every helper is given back");
}

/// A manifest of blob `one`'s three files, packed in blob `seg` of term 1,
/// with `seg` put at the key the manifest resolves to.
fn manifest_world(st: &Emulator, one: &[u8]) -> Vec<u8> {
    let big = u64::try_from(BIG).expect("fits");
    let packed = |offset: u64, length: u64| {
        FileLocation::Packed {
            term_dir: "t=1",
            blob: "seg",
            offset,
            length,
        }
        .encode()
    };
    // ALLOC: test data.
    let files = vec![
        ManifestEntry {
            name: "_0.si",
            location: packed(0, 10),
            length: 10,
        },
        ManifestEntry {
            name: "_0.fdt",
            location: packed(10, big),
            length: big,
        },
        ManifestEntry {
            name: "_0.fdx",
            location: packed(big.saturating_add(10), 7),
            length: 7,
        },
    ];
    let value = encode_manifest(1, None, &files, -1, -1).expect("encoded");
    let manifest = CommitManifest::parse(&value).expect("parsed");
    let key = SHARD
        .resolve("base/", &manifest)
        .expect("resolved")
        .first()
        .map(|f| f.key.clone())
        .expect("a file");
    st.put(&key, &mut SliceSource::new(one), &mut [0u8; 1 << 16])
        .expect("put");
    value
}

const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

#[test]
fn a_fanout_of_one_reads_as_a_serial_restore_does() {
    let (st, one, _, _) = world();
    let value = manifest_world(&st, &one);
    let before = (
        st.meter().count(S3Op::GetRange),
        st.meter().count(S3Op::Get),
    );
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::serial();
    assert!(fanout.helper().is_none(), "a fan-out of one has no helpers");
    let restored = restore_value_fanned(
        &st,
        "base/",
        &SHARD,
        (&value, 7),
        &dir,
        &mut [0u8; 1 << 16],
        &fanout,
    )
    .expect("restored");
    assert_eq!((restored.term, restored.generation), (1, 7));
    assert_eq!(read(&dir, "_0.si"), one.get(..10).expect("head"));
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_0.fdx"), one.get(10 + BIG..).expect("tail"));
    // One span over the whole blob, as a serial restore reads it.
    assert_eq!(
        (
            st.meter().count(S3Op::GetRange),
            st.meter().count(S3Op::Get)
        ),
        (before.0.saturating_add(1), before.1)
    );
}

#[test]
fn a_fanout_above_one_reads_the_manifest_s_large_file_in_parts() {
    let (st, one, _, _) = world();
    let value = manifest_world(&st, &one);
    let before = st.meter().count(S3Op::GetRange);
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    restore_value_fanned(
        &st,
        "base/",
        &SHARD,
        (&value, 7),
        &dir,
        &mut [0u8; 1 << 16],
        &fanout,
    )
    .expect("restored");
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_0.fdx"), one.get(10 + BIG..).expect("tail"));
    // Three parts and the two spans around them.
    assert_eq!(st.meter().count(S3Op::GetRange), before.saturating_add(5));
    assert_eq!(fanout.out(), 0);
}

#[test]
fn a_restore_with_every_helper_out_reads_every_piece_itself() {
    let (st, one, two, blobs) = world();
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(3);
    let held = (fanout.helper(), fanout.helper());
    assert!(fanout.helper().is_none(), "all taken by another restore");
    fanned(&st, blobs, &dir, &mut [0u8; 1 << 16], &fanout).expect("restored");
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_1.cfs"), two);
    assert_eq!(fanout.out(), 2, "the other restore's helpers stay out");
    drop(held);
    assert_eq!(fanout.out(), 0);
}

#[test]
fn a_span_that_fails_while_helpers_read_fails_the_restore_by_its_file() {
    let (st, _, _, mut blobs) = world();
    // `two` holds 300 bytes; its file now claims more.
    // ALLOC: test data.
    blobs.insert("two".to_owned(), vec![member("_1.cfs", 0, Some(400))]);
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    let err = fanned(&st, blobs, &dir, &mut [0u8; 1 << 16], &fanout).expect_err("short");
    assert!(
        matches!(err, RestoreError::Short(ref name) if name == "_1.cfs"),
        "{err}"
    );
    assert_eq!(fanout.out(), 0, "every helper is given back");
}

#[test]
fn helpers_are_bounded_node_wide_and_given_back() {
    let fanout = ReadFanout::new(3);
    let a = fanout.helper().expect("first");
    let b = fanout.helper().expect("second");
    assert!(
        fanout.helper().is_none(),
        "two helpers past each restore's own"
    );
    assert_eq!(fanout.out(), 2);
    drop(a);
    assert!(fanout.helper().is_some());
    drop(b);
    assert_eq!(fanout.out(), 0);
    assert_eq!(ReadFanout::new(0).fanout(), 1);
    assert_eq!(ReadFanout::new(1000).fanout(), 64);
}

#[test]
fn a_blob_shorter_than_a_part_fails_the_restore_and_publishes_nothing() {
    let (st, _, _, mut blobs) = world();
    if let Some(one) = blobs.get_mut("one") {
        // The large file claims more than the blob holds.
        one.retain(|m| m.name == "_0.fdt");
        if let Some(m) = one.first_mut() {
            m.length = Some(u64::try_from(BIG + 100).expect("fits"));
        }
    }
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    let err = fanned(&st, blobs, &dir, &mut [0u8; 1 << 16], &fanout).expect_err("short");
    assert!(
        matches!(err, RestoreError::Short(ref name) if name == "_0.fdt"),
        "{err}"
    );
    assert!(
        dir.open("_0.fdt").is_err(),
        "a failed file is never readable"
    );
    assert_eq!(fanout.out(), 0);
}

#[test]
fn a_directory_that_does_not_keep_files_in_memory_reads_large_files_in_their_span() {
    let (st, one, _, blobs) = world();
    // ALLOC: test data.
    let tmp = std::env::temp_dir().join(format!("pieces-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).expect("dir");
    let dir = lucene_store::FsDirectory::open(&tmp);
    let fanout = ReadFanout::new(4);
    fanned(&st, blobs, &dir, &mut [0u8; 1 << 16], &fanout).expect("restored");
    // ALLOC: test data.
    let fdt = dir.open("_0.fdt").expect("restored").to_vec();
    assert_eq!(fdt, one.get(10..10 + BIG).expect("big"));
    // `one` and `two` whole, no parts.
    assert_eq!(st.meter().count(S3Op::GetRange), 1);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Blob `one`'s three files as a hand-over fetches them, in no order.
fn fetch_list() -> Vec<FileAt> {
    let big = u64::try_from(BIG).expect("fits");
    let at = |name: &str, offset: u64, length: u64| FileAt {
        // ALLOC: test data, one name.
        name: name.to_owned(),
        // ALLOC: test data, one key.
        key: "one".to_owned(),
        offset,
        length,
    };
    // ALLOC: test data.
    vec![
        at("_0.fdx", big.saturating_add(10), 7),
        at("_0.si", 0, 10),
        at("_0.fdt", 10, big),
    ]
}

#[test]
fn files_named_by_a_hand_over_are_read_in_parts_above_a_fanout_of_one() {
    let (st, one, _, _) = world();
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    restore_files_fanned(&st, &fetch_list(), &dir, &mut [0u8; 1 << 16], &fanout).expect("restored");
    assert_eq!(read(&dir, "_0.si"), one.get(..10).expect("head"));
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_0.fdx"), one.get(10 + BIG..).expect("tail"));
    // Three parts and the two spans around them.
    assert_eq!(st.meter().count(S3Op::GetRange), 5);
    assert_eq!(fanout.out(), 0);
}

#[test]
fn files_named_by_a_hand_over_are_read_as_before_at_a_fanout_of_one() {
    let (st, one, _, _) = world();
    let dir = ByteBuffersDirectory::new();
    restore_files_fanned(
        &st,
        &fetch_list(),
        &dir,
        &mut [0u8; 1 << 16],
        &ReadFanout::serial(),
    )
    .expect("restored");
    assert_eq!(read(&dir, "_0.si"), one.get(..10).expect("head"));
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(read(&dir, "_0.fdx"), one.get(10 + BIG..).expect("tail"));
    assert_eq!(st.meter().count(S3Op::GetRange), 1, "one span a blob");
}

#[test]
fn a_hand_over_file_past_its_blob_fails_the_restore_by_that_file() {
    let (st, _, _, _) = world();
    let mut files = fetch_list();
    if let Some(tail) = files.iter_mut().find(|f| f.name == "_0.fdx") {
        tail.length = 100;
    }
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::new(4);
    let err =
        restore_files_fanned(&st, &files, &dir, &mut [0u8; 1 << 16], &fanout).expect_err("short");
    assert!(
        matches!(err, RestoreError::Short(ref name) if name == "_0.fdx"),
        "{err}"
    );
    assert_eq!(fanout.out(), 0);
}
