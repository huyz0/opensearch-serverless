//! [`LocalOnly`]: ranged reads across held extents, and nothing else.

// ARITH: test offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_testkit::TempDir;

use super::*;
use crate::chunk::SliceSource;

fn pattern(n: usize) -> Vec<u8> {
    // ALLOC: test data.
    (0..n).map(|i| u8::try_from(i % 251).unwrap_or(0)).collect()
}

/// A store holding `runs` of the blob `key`, whose bytes are `pattern`.
fn holding(dir: &TempDir, key: &str, runs: &[(u64, u64)]) -> LocalOnly {
    let local = Arc::new(FsStore::new(dir.path()).unwrap());
    let extents = Arc::new(Extents::new(16));
    let bytes = pattern(1_000);
    for &(offset, len) in runs {
        let (from, to) = (offset as usize, (offset + len) as usize);
        local
            .put(
                &local_key(key, offset, len),
                &mut SliceSource::new(&bytes[from..to]),
                &mut [0u8; 64],
            )
            .unwrap();
        extents.hold(key, offset, len).unwrap();
    }
    LocalOnly::new(local, extents)
}

fn read(store: &LocalOnly, key: &str, start: u64, len: u64) -> BlobResult<(Vec<u8>, GetOutcome)> {
    // ALLOC: test data.
    let mut got = Vec::new();
    let out = store.get(
        key,
        ByteRange::From { start, len },
        &mut [0u8; 7],
        &mut |chunk: &[u8]| {
            got.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok((got, out))
}

#[test]
fn a_range_runs_across_extents_that_touch() {
    let dir = TempDir::new("local-only-touch");
    let store = holding(&dir, "seg/a", &[(100, 50), (150, 30), (0, 20)]);
    let (got, out) = read(&store, "seg/a", 120, 50).unwrap();
    assert_eq!(got, pattern(1_000)[120..170]);
    assert_eq!((out.bytes, out.object_len), (50, 180));
    let (got, _) = read(&store, "seg/a", 150, 30).unwrap();
    assert_eq!(got, pattern(1_000)[150..180]);
}

#[test]
fn a_byte_no_extent_holds_is_never_read_from_anywhere() {
    let dir = TempDir::new("local-only-gap");
    let store = holding(&dir, "seg/a", &[(0, 20), (30, 10)]);
    let mut sent = 0;
    let first = store.get(
        "seg/a",
        ByteRange::From { start: 20, len: 5 },
        &mut [0u8; 8],
        &mut |c: &[u8]| {
            sent += c.len();
            Ok(())
        },
    );
    assert!(matches!(first, Err(BlobError::NotFound)), "{first:?}");
    assert_eq!(sent, 0, "nothing served");
    let across = read(&store, "seg/a", 10, 25);
    assert!(matches!(across, Err(BlobError::Stream(_))), "{across:?}");
    assert!(matches!(
        read(&store, "seg/b", 0, 1),
        Err(BlobError::NotFound)
    ));
}

#[test]
fn a_copy_of_another_length_than_its_extent_is_refused() {
    let dir = TempDir::new("local-only-short");
    let store = holding(&dir, "seg/a", &[(0, 20)]);
    // The index says 40 bytes; the file under that key holds 20.
    store.extents.hold("seg/a", 0, 40).unwrap();
    store
        .local
        .put(
            &local_key("seg/a", 0, 40),
            &mut SliceSource::new(&pattern(20)),
            &mut [0u8; 64],
        )
        .unwrap();
    let got = read(&store, "seg/a", 10, 25);
    assert!(matches!(got, Err(BlobError::Corrupt(_))), "{got:?}");
}

#[test]
fn a_whole_get_is_not_found_and_every_other_call_is_denied() {
    let dir = TempDir::new("local-only-deny");
    let store = holding(&dir, "seg/a", &[(0, 20)]);
    let whole = store.get(
        "seg/a",
        ByteRange::Full,
        &mut [0u8; 8],
        &mut |_: &[u8]| Ok(()),
    );
    assert!(matches!(whole, Err(BlobError::NotFound)));
    let mut body = SliceSource::new(b"x");
    assert!(matches!(
        store.put("k", &mut body, &mut [0u8; 8]),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        store.create_if_absent("k", &mut SliceSource::new(b"x"), &mut [0u8; 8]),
        Err(BlobError::Denied)
    ));
    assert!(matches!(store.head("seg/a"), Err(BlobError::Denied)));
    assert!(matches!(store.delete("seg/a"), Err(BlobError::Denied)));
    // LIST: refused before any request; the test checks the refusal.
    assert!(matches!(
        store.list_prefix("s", None, 10, &mut |_, _| {}),
        Err(BlobError::Denied)
    ));
    // LIST: refused before any request.
    assert!(matches!(
        store.list_children("s", None, 10, &mut |_| {}),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        store.read_register("r", &mut [0u8; 8]),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        store.swap_register("r", 1, b"v"),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        store.create_register("r", b"v"),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        store.delete_register("r", 1),
        Err(BlobError::Denied)
    ));
}

#[test]
fn overlapping_extents_serve_from_the_one_running_furthest() {
    let dir = TempDir::new("local-only-overlap");
    let store = holding(&dir, "seg/a", &[(0, 20), (10, 30)]);
    let (got, out) = read(&store, "seg/a", 5, 30).unwrap();
    assert_eq!(got, pattern(1_000)[5..35]);
    assert_eq!(out.object_len, 40);
}

#[test]
fn a_range_of_no_bytes_reads_nothing_where_its_first_byte_is_held() {
    let dir = TempDir::new("local-only-empty");
    let store = holding(&dir, "seg/a", &[(0, 20)]);
    let (got, out) = read(&store, "seg/a", 5, 0).unwrap();
    assert!(got.is_empty());
    assert_eq!((out.bytes, out.object_len), (0, 20));
    assert!(matches!(
        read(&store, "seg/a", 20, 0),
        Err(BlobError::NotFound)
    ));
}

#[test]
fn an_extent_gone_after_some_bytes_were_served_is_never_read_as_absent() {
    let dir = TempDir::new("local-only-gone");
    let store = holding(&dir, "seg/a", &[(0, 20), (20, 20)]);
    store.local.delete(&local_key("seg/a", 20, 20)).unwrap();
    let got = read(&store, "seg/a", 10, 20);
    assert!(matches!(got, Err(BlobError::Stream(_))), "{got:?}");
    // A sink's own failure on the second extent is passed on as it is.
    let mut seen = 0;
    let failed = holding(
        &TempDir::new("local-only-sink"),
        "seg/a",
        &[(0, 20), (20, 20)],
    )
    .get(
        "seg/a",
        ByteRange::From { start: 10, len: 20 },
        &mut [0u8; 64],
        &mut |c: &[u8]| {
            seen += c.len();
            if seen > 10 {
                return Err(BlobError::Stream("the sink is full"));
            }
            Ok(())
        },
    );
    assert!(
        matches!(failed, Err(BlobError::Stream("the sink is full"))),
        "{failed:?}"
    );
}
