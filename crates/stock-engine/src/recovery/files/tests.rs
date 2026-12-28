//! `MultiFileWriter`: chunks land in order whatever order they come in,
//! the waiting ones stay under their bound, a file is checked against what
//! it was announced as, and nothing temporary outlives the writer.

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use lucene_store::ByteBuffersDirectory;

use super::*;

/// A file Lucene would accept: `payload`, then the codec footer (magic,
/// algorithm 0, the CRC of everything before the CRC).
fn lucene_file(payload: &[u8]) -> Vec<u8> {
    let mut out = payload.to_vec();
    out.extend_from_slice(&0xc028_93e8_u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    let crc = u64::from(crc32fast::hash(&out));
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

fn announced(name: &str, bytes: &[u8]) -> StoreFileMetadata {
    let crc = bytes
        .get(bytes.len() - 8..)
        .map(|b| u64::from_be_bytes(b.try_into().unwrap_or([0; 8])))
        .unwrap_or(0);
    StoreFileMetadata {
        name: name.to_owned(),
        length: bytes.len() as i64,
        checksum: digest(crc),
        written_by: "10.6.0".to_owned(),
        hash: Vec::new(),
    }
}

fn chunks(bytes: &[u8], size: usize) -> Vec<(u64, Vec<u8>, bool)> {
    let n = bytes.chunks(size).count();
    bytes
        .chunks(size)
        .enumerate()
        .map(|(i, c)| ((i * size) as u64, c.to_vec(), i + 1 == n))
        .collect()
}

fn listing(dir: &ByteBuffersDirectory) -> Vec<String> {
    let mut names = dir.list_all().expect("lists");
    names.sort();
    names
}

#[test]
fn chunks_out_of_order_land_in_order_and_rename_over_the_names() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[7u8; 1000]);
    let b = lucene_file(b"small");
    let mut writer = MultiFileWriter::new(&dir, "recovery.r1.", 1024);
    let mut parts = chunks(&a, 300);
    parts.swap(0, 2);
    parts.swap(1, 3);
    for (pos, bytes, last) in parts {
        writer
            .write_chunk(&announced("_0.cfs", &a), pos, bytes, last)
            .expect("takes a chunk");
    }
    assert_eq!(writer.pending_bytes(), 0);
    writer
        .write_chunk(&announced("_0.si", &b), 0, b.clone(), true)
        .expect("one chunk");
    assert!(writer.all_finished());
    assert_eq!(listing(&dir), ["recovery.r1._0.cfs", "recovery.r1._0.si"]);
    writer.rename_all().expect("renames");
    drop(writer);
    assert_eq!(listing(&dir), ["_0.cfs", "_0.si"]);
    assert_eq!(&*dir.open("_0.cfs").expect("opens"), a.as_slice());
    assert_eq!(&*dir.open("_0.si").expect("opens"), b.as_slice());
}

#[test]
fn a_waiting_chunk_over_the_bound_is_refused() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[1u8; 1000]);
    let md = announced("_0.cfs", &a);
    let mut writer = MultiFileWriter::new(&dir, "recovery.r2.", 500);
    let parts = chunks(&a, 300);
    writer
        .write_chunk(&md, parts[1].0, parts[1].1.clone(), false)
        .expect("waits");
    assert_eq!(writer.pending_bytes(), 300);
    let refused = writer.write_chunk(&md, parts[2].0, parts[2].1.clone(), false);
    assert!(matches!(refused, Err(EngineError::Recovery(m)) if m.contains("over 500")));
    let again = writer.write_chunk(&md, parts[1].0, parts[1].1.clone(), false);
    assert!(matches!(again, Err(EngineError::Recovery(m)) if m.contains("overlaps")));
}

#[test]
fn a_file_whose_bytes_are_not_the_announced_ones_is_refused() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[3u8; 100]);
    let mut flipped = a.clone();
    flipped[10] ^= 1;
    let mut writer = MultiFileWriter::new(&dir, "recovery.r3.", 0);
    let refused = writer.write_chunk(&announced("_0.cfs", &a), 0, flipped, true);
    assert!(
        matches!(&refused, Err(EngineError::Corrupted(m)) if m.contains("resource=_0.cfs")),
        "{refused:?}"
    );
    drop(writer);
    assert!(
        listing(&dir).is_empty(),
        "the temporary file goes with the writer"
    );
}

#[test]
fn a_chunk_past_the_announced_length_or_a_short_last_chunk_is_refused() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[4u8; 50]);
    let mut writer = MultiFileWriter::new(&dir, "recovery.r4.", 0);
    let mut long = a.clone();
    long.push(0);
    let past = writer.write_chunk(&announced("_0.cfs", &a), 0, long, true);
    assert!(matches!(past, Err(EngineError::Corrupted(m)) if m.contains("past EOF")));
    let short = writer.write_chunk(&announced("_1.cfs", &a), 0, a[..20].to_vec(), true);
    assert!(matches!(short, Err(EngineError::Corrupted(m)) if m.contains("writtenLength=20")));
}

#[test]
fn a_dropped_writer_leaves_no_temporary_file() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[5u8; 1000]);
    let mut writer = MultiFileWriter::new(&dir, "recovery.r5.", 1024);
    let parts = chunks(&a, 300);
    writer
        .write_chunk(&announced("_0.cfs", &a), 0, parts[0].1.clone(), false)
        .expect("takes");
    writer
        .write_chunk(
            &announced("_0.cfs", &a),
            parts[2].0,
            parts[2].1.clone(),
            false,
        )
        .expect("waits");
    let b = lucene_file(b"x");
    writer
        .write_chunk(&announced("_0.si", &b), 0, b, true)
        .expect("finishes");
    assert!(!writer.all_finished());
    assert!(
        matches!(writer.rename_all(), Err(EngineError::Recovery(m)) if m.contains("not complete"))
    );
    drop(writer);
    assert!(listing(&dir).is_empty());
}

#[test]
fn nothing_is_taken_after_the_rename() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(b"abc");
    let mut writer = MultiFileWriter::new(&dir, "recovery.r6.", 0);
    writer
        .write_chunk(&announced("_0.si", &a), 0, a.clone(), true)
        .expect("takes");
    writer.rename_all().expect("renames");
    let late = writer.write_chunk(&announced("_1.si", &a), 0, a, true);
    assert!(matches!(late, Err(EngineError::Recovery(_))));
    let twice = MultiFileWriter::new(&dir, "recovery.r6.", 0).temp_name("_0.si");
    assert_eq!(twice, "recovery.r6._0.si");
}

#[test]
fn a_waiting_chunk_that_overlaps_another_is_refused() {
    let dir = ByteBuffersDirectory::new();
    let a = lucene_file(&[1u8; 1000]);
    let md = announced("_0.cfs", &a);
    let mut writer = MultiFileWriter::new(&dir, "recovery.r5.", 1 << 20);
    writer
        .write_chunk(&md, 300, a[300..600].to_vec(), false)
        .expect("waits");
    let into = writer.write_chunk(&md, 500, a[500..700].to_vec(), false);
    assert!(matches!(into, Err(EngineError::Recovery(m)) if m.contains("overlaps")));
    let over = writer.write_chunk(&md, 100, a[100..400].to_vec(), false);
    assert!(matches!(over, Err(EngineError::Recovery(m)) if m.contains("overlaps")));
    writer
        .write_chunk(&md, 600, a[600..700].to_vec(), false)
        .expect("next to it");
}

#[test]
fn a_file_shorter_than_its_footer_is_refused() {
    let dir = ByteBuffersDirectory::new();
    let md = announced("_0.si", &[0u8; 8]);
    let mut writer = MultiFileWriter::new(&dir, "recovery.r6.", 1 << 20);
    let refused = writer.write_chunk(&md, 0, vec![0u8; 8], true);
    assert!(
        matches!(refused, Err(EngineError::Corrupted(m)) if m.contains("shorter than its footer"))
    );
}
