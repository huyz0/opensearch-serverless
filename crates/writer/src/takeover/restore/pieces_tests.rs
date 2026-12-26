//! Fanned restores against the in-process store: the same files as a serial
//! restore, one GET a part of a large file, helpers given back.

use std::collections::BTreeMap;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_blob::{Emulator, S3Op, SliceSource};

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
    // Three parts of the large file, the span of the rest of `one` (gap
    // included), and `two` whole.
    assert_eq!(st.meter().count(S3Op::GetRange), 4);
    assert_eq!(st.meter().count(S3Op::Get), 1);
    assert_eq!(fanout.out(), 0, "every helper is given back");
}

#[test]
fn a_fanout_of_one_reads_as_a_serial_restore_does() {
    let (st, one, _, blobs) = world();
    let dir = ByteBuffersDirectory::new();
    let fanout = ReadFanout::serial();
    // The fan-out of one goes through `restore_value_as`; its blob plan is
    // the serial one, a span a blob.
    for (blob, members) in &blobs {
        spread(&st, blob, members, &dir, &mut [0u8; 1 << 16]).expect("spread");
    }
    assert_eq!(fanout.fanout(), 1);
    assert!(fanout.helper().is_none(), "a fan-out of one has no helpers");
    assert_eq!(read(&dir, "_0.fdt"), one.get(10..10 + BIG).expect("big"));
    assert_eq!(st.meter().count(S3Op::GetRange), 1);
    assert_eq!(st.meter().count(S3Op::Get), 1);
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
fn a_directory_without_sized_files_reads_large_files_in_their_span() {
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
