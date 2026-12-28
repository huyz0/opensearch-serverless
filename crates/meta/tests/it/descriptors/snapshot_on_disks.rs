//! docs/specs/ebs-snapshots AC-3 to AC-7: a take of an index on node disks
//! puts a compact blob of each writer's blob's named files in the bucket,
//! put together from the nodes holding them, before the record names it;
//! a repeat, and a take after a later commit, send only what is new;
//! refusals come before any PUT; a commit its holders let go is read again.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use oss_blob::S3Op::{Head, Put};
use oss_blob::copy::{RangeSource, lucene_file};
use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, Emulator, GetOutcome};
use oss_format::{
    CommitManifest, FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest,
    encode_segment_header, manifest_with_holders,
};
use oss_meta::{
    CaptureError, DeleteMode, DescriptorStore, OnDisksError, OnDisksUpload, PeerRanges,
    SnapshotTaker, blobs_of,
};

use crate::descriptors::point_in_time::buf;
use crate::descriptors::{BASE, counted};

/// One file of a blob: its name and bytes.
pub(crate) type File = (&'static str, Vec<u8>);

/// What the fake holders do on a read.
#[derive(Default)]
pub(crate) struct Holders {
    /// Each blob's bytes as the writer laid them out, by key.
    pub(crate) blobs: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Reads still to answer as not held.
    pub(crate) misses: AtomicU64,
    /// Run once, at the first miss.
    pub(crate) on_miss: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// A byte offset to flip in what is served.
    pub(crate) flip: Mutex<Option<u64>>,
    /// Whether no node is reached.
    pub(crate) unreached: bool,
    /// Ranges served.
    pub(crate) reads: AtomicU64,
}

impl RangeSource for Holders {
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let ByteRange::From { start, len } = range else {
            return Err(BlobError::InvalidArgument("ranges only"));
        };
        if self
            .misses
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |m| m.checked_sub(1))
            .is_ok()
        {
            if let Some(f) = self.on_miss.lock().unwrap().take() {
                f();
            }
            return Err(BlobError::NotFound);
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let blobs = self.blobs.lock().unwrap();
        let blob = blobs.get(key).ok_or(BlobError::NotFound)?;
        let (s, e) = (start as usize, (start + len) as usize);
        let mut bytes = blob.get(s..e).ok_or(BlobError::NotFound)?.to_vec();
        if let Some(at) = *self.flip.lock().unwrap()
            && (start..start + len).contains(&at)
        {
            bytes[(at - start) as usize] ^= 1;
        }
        for chunk in bytes.chunks(buf.len().min(700)) {
            sink.accept(chunk)?;
        }
        Ok(GetOutcome {
            object_len: start + len,
            bytes: len,
        })
    }
}

impl PeerRanges for Holders {
    fn with_nodes(
        &self,
        nodes: &[String],
        read: &mut dyn FnMut(&dyn RangeSource) -> BlobResult<()>,
    ) -> BlobResult<bool> {
        assert!(!nodes.is_empty());
        if self.unreached {
            return Ok(false);
        }
        read(self).map(|()| true)
    }
}

const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

fn ebs_index(d: &DescriptorStore) {
    let mut record = IndexRecord::new("logs", "u1", 1);
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    d.create(&record, 1, &mut buf()).unwrap();
}

/// Lays out `files` as the writer's blob `blob` of term 1, recording it
/// with the holders and each file's location; the zero-length file gets
/// its own location as the writer gives it.
pub(crate) fn lay_out<'a>(
    h: &Holders,
    blob: &'a str,
    files: &'a [File],
    entries: &mut Vec<(String, String, u64)>,
) {
    let named: Vec<(&str, u64)> = files
        .iter()
        .filter(|(_, b)| !b.is_empty())
        .map(|(n, b)| (*n, b.len() as u64))
        .collect();
    let mut bytes = encode_segment_header(&named).unwrap();
    for (name, body) in files {
        let location = if body.is_empty() {
            FileLocation::OnDisks {
                term_dir: "t=1",
                blob: name,
                offset: 0,
                length: 0,
            }
        } else {
            FileLocation::OnDisks {
                term_dir: "t=1",
                blob,
                offset: bytes.len() as u64,
                length: body.len() as u64,
            }
        };
        entries.push((name.to_string(), location.encode(), body.len() as u64));
        if !body.is_empty() {
            bytes.extend_from_slice(body);
        }
    }
    let first = files.iter().find(|(_, b)| !b.is_empty()).unwrap();
    let key = SHARD
        .blob_key(
            BASE,
            first.0,
            &FileLocation::parse(&entries.iter().find(|e| e.0 == first.0).unwrap().1).unwrap(),
        )
        .unwrap()
        .0;
    h.blobs.lock().unwrap().insert(key, bytes);
}

/// Publishes a commit of `term` naming `entries`, held by `holders`.
pub(crate) fn publish(
    store: &dyn BlobStore,
    term: u64,
    entries: &[(String, String, u64)],
    holders: &[&str],
) {
    let list: Vec<ManifestEntry<'_>> = entries
        .iter()
        .map(|(n, l, len)| ManifestEntry {
            name: n,
            location: l.clone(),
            length: *len,
        })
        .collect();
    let plain = encode_manifest(term, Some("w1"), &list, -1, -1).unwrap();
    let value = manifest_with_holders(&plain, holders).unwrap_or(plain);
    let key = SHARD.manifest_key(BASE).unwrap();
    let mut b = buf();
    match store.read_register(&key, &mut b).unwrap() {
        Some(read) => {
            store.swap_register(&key, read.generation, &value).unwrap();
        }
        None => {
            store.create_register(&key, &value).unwrap();
        }
    }
}

pub(crate) struct Rig {
    pub(crate) store: Arc<Emulator>,
    pub(crate) d: DescriptorStore,
    pub(crate) taker: SnapshotTaker,
    pub(crate) holders: Holders,
    pub(crate) entries: Vec<(String, String, u64)>,
    /// Files a later commit added.
    pub(crate) later: Vec<(String, String, u64)>,
}

/// An `ebs` index whose one shard's commit names two blobs as the writer
/// lays them out: `_0` of two files and an empty one, and `_1` of one file
/// and the commit point.
pub(crate) fn rig(holders: Holders) -> Rig {
    let store = Arc::new(Emulator::new(64 << 20, 1));
    let dyn_store: Arc<dyn BlobStore> = store.clone();
    let d = DescriptorStore::new(Arc::clone(&dyn_store), BASE, DeleteMode::Conditional).unwrap();
    ebs_index(&d);
    let mut entries = Vec::new();
    let zero: &'static [File] = Box::leak(Box::new([
        ("_0.cfe", lucene_file(&[1_u8; 300])),
        ("_0.cfs", lucene_file(&[2_u8; 5_000])),
        ("_0.liv", Vec::new()),
    ]));
    let one: &'static [File] = Box::leak(Box::new([
        ("_1.cfs", lucene_file(&[3_u8; 2_000])),
        ("segments_2", lucene_file(&[4_u8; 90])),
    ]));
    lay_out(&holders, "_0-a.seg", zero, &mut entries);
    lay_out(&holders, "_1-b.seg", one, &mut entries);
    publish(&*store, 2, &entries, &["h1", "h2"]);
    let taker = SnapshotTaker::new(dyn_store, BASE);
    Rig {
        store,
        d,
        taker,
        holders,
        entries,
        later: Vec::new(),
    }
}

pub(crate) fn take(r: &Rig, max: u64) -> Result<oss_format::ShardCapture, OnDisksError> {
    let described = r
        .taker
        .describe_with(&r.d, "logs", &mut buf(), true)
        .unwrap();
    assert!(described.on_disks());
    let (mut a, mut b) = (vec![0_u8; 4096], vec![0_u8; 1024]);
    let mut upload = OnDisksUpload::new(&r.holders, max, (&mut a, &mut b));
    r.taker
        .capture_shard_on_disks(&described, 0, &mut buf(), &mut upload)
}

pub(crate) fn count(n: &[(oss_blob::S3Op, u64)], op: oss_blob::S3Op) -> u64 {
    n.iter().filter(|(o, _)| *o == op).map(|(_, c)| c).sum()
}

pub(crate) fn object(store: &Emulator, key: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut b = vec![0_u8; 4096];
    store
        .get(key, ByteRange::Full, &mut b, &mut |c: &[u8]| {
            out.extend_from_slice(c);
            Ok(())
        })
        .ok()
        .map(|_| out)
}

/// The keys of the compact blobs the current commit needs.
pub(crate) fn compact_keys(r: &Rig) -> Vec<String> {
    let mut b = buf();
    let key = SHARD.manifest_key(BASE).unwrap();
    let read = r.store.read_register(&key, &mut b).unwrap().unwrap();
    let manifest = CommitManifest::parse(&b[..read.len]).unwrap();
    blobs_of(BASE, &SHARD, &manifest)
        .unwrap()
        .iter()
        .map(|blob| blob.key().to_owned())
        .collect()
}

/// Each file of the record that has bytes reads, at its recorded range,
/// the bytes the writer laid out for it, from an object that is not the
/// writer's blob; each such object starts with the header of the files the
/// record names in it, which end where the object does.
pub(crate) fn assert_restorable(r: &Rig, shard: &oss_format::ShardCapture) {
    let blobs = r.holders.blobs.lock().unwrap();
    let mut compact: BTreeMap<String, Vec<(u64, String, u64)>> = BTreeMap::new();
    for (name, location) in &shard.files {
        let parsed = FileLocation::parse(location).unwrap();
        assert!(matches!(parsed, FileLocation::Packed { .. }), "{location}");
        let (key, offset) = SHARD.blob_key(BASE, name, &parsed).unwrap();
        let (_, len) = parsed.range().unwrap();
        if len == 0 {
            continue;
        }
        assert!(!blobs.contains_key(&key), "{name} names the writer's key");
        let written = &r
            .entries
            .iter()
            .chain(&r.later)
            .find(|e| &e.0 == name)
            .unwrap()
            .1;
        let written = FileLocation::parse(written).unwrap();
        let (source, at) = SHARD.blob_key(BASE, name, &written).unwrap();
        let object = object(&r.store, &key).unwrap();
        compact
            .entry(key.clone())
            .or_default()
            .push((offset, name.clone(), len));
        assert_eq!(
            object.get(offset as usize..(offset + len) as usize),
            blobs[&source].get(at as usize..(at + len) as usize),
            "{name}"
        );
    }
    for (key, mut files) in compact {
        files.sort();
        let named: Vec<(&str, u64)> = files.iter().map(|(_, n, l)| (n.as_str(), *l)).collect();
        let header = encode_segment_header(&named).unwrap();
        let object = object(&r.store, &key).unwrap();
        assert_eq!(&object[..header.len()], &header[..], "{key}");
        let (o, _, l) = files.last().unwrap();
        assert_eq!(object.len() as u64, o + l, "{key}");
    }
}

#[test]
fn without_the_switch_an_ebs_index_is_refused_at_describe() {
    let r = rig(Holders::default());
    assert!(matches!(
        r.taker.describe(&r.d, "logs", &mut buf()),
        Err(CaptureError::OnNodeDisks)
    ));
}

#[test]
fn a_take_puts_each_blob_put_together_from_holders_and_a_repeat_sends_nothing() {
    let r = rig(Holders::default());
    let (shard, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap());
    // `_0`, `_1`'s own file, and the commit point apart.
    assert_eq!((count(&n, Head), count(&n, Put)), (3, 3), "{n:?}");
    assert_eq!(shard.files.len(), r.entries.len());
    assert_restorable(&r, &shard);
    for key in r.holders.blobs.lock().unwrap().keys() {
        assert_eq!(
            object(&r.store, key),
            None,
            "the writer's key stays free: {key}"
        );
    }
    let reads = r.holders.reads.load(Ordering::SeqCst);
    let (_, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap());
    assert_eq!((count(&n, Head), count(&n, Put)), (3, 0), "{n:?}");
    assert_eq!(
        r.holders.reads.load(Ordering::SeqCst),
        reads,
        "no holder read"
    );
}

#[test]
fn a_blob_past_the_take_bound_is_refused_before_any_put() {
    let r = rig(Holders::default());
    let (e, n) = counted(r.store.meter(), || take(&r, 1_000).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Unsupported(ref w) if w.contains("max_upload_bytes")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
}

#[test]
fn a_blob_past_one_put_is_refused_before_any_put() {
    let r = rig(Holders::default());
    let entries: Vec<_> = r
        .entries
        .iter()
        .map(|(n, l, len)| {
            if n == "_1.cfs" {
                let huge = 6_u64 << 30;
                let offset = encode_segment_header(&[("_1.cfs", huge)]).unwrap().len() as u64;
                let l = FileLocation::OnDisks {
                    term_dir: "t=1",
                    blob: "_1-b.seg",
                    offset,
                    length: huge,
                }
                .encode();
                (n.clone(), l, huge)
            } else {
                (n.clone(), l.clone(), *len)
            }
        })
        .collect();
    publish(&*r.store, 3, &entries, &["h1"]);
    let (e, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Unsupported(ref w) if w.contains("one PUT")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
}

#[test]
fn overlapping_files_of_one_blob_are_refused_before_any_put() {
    let r = rig(Holders::default());
    let entries: Vec<_> = r
        .entries
        .iter()
        .map(|(n, l, len)| {
            let at = FileLocation::parse(l).unwrap();
            match at {
                FileLocation::OnDisks {
                    term_dir,
                    blob,
                    offset,
                    length,
                } if n == "_0.cfs" => (
                    n.clone(),
                    FileLocation::OnDisks {
                        term_dir,
                        blob,
                        offset: offset - 1,
                        length,
                    }
                    .encode(),
                    *len,
                ),
                _ => (n.clone(), l.clone(), *len),
            }
        })
        .collect();
    publish(&*r.store, 3, &entries, &["h1"]);
    let (e, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Unsupported(ref w) if w.contains("inside the file before it")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
}

#[test]
fn no_node_named_or_reached_is_refused_before_any_put() {
    let r = rig(Holders {
        unreached: true,
        ..Holders::default()
    });
    let (e, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Unsupported(ref w) if w.contains("reaches none")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
    let r = rig(Holders::default());
    let plain = encode_manifest(
        2,
        None,
        &r.entries
            .iter()
            .map(|(n, l, len)| ManifestEntry {
                name: n,
                location: l.clone(),
                length: *len,
            })
            .collect::<Vec<_>>(),
        -1,
        -1,
    )
    .unwrap();
    let key = SHARD.manifest_key(BASE).unwrap();
    let read = r.store.read_register(&key, &mut buf()).unwrap().unwrap();
    r.store
        .swap_register(&key, read.generation, &plain)
        .unwrap();
    let (e, n) = counted(r.store.meter(), || take(&r, u64::MAX).unwrap_err());
    assert!(
        matches!(e, OnDisksError::Unsupported(ref w) if w.contains("names no node")),
        "{e}"
    );
    assert_eq!(count(&n, Put), 0);
}

#[test]
fn a_commit_its_holders_let_go_is_read_again_at_the_newest() {
    let r = rig(Holders::default());
    // The first read misses, and meanwhile a newer commit is published.
    let store = Arc::clone(&r.store);
    let newer = r.entries.clone();
    r.holders.misses.store(1, Ordering::SeqCst);
    *r.holders.on_miss.lock().unwrap() = Some(Box::new(move || {
        publish(&*store, 5, &newer, &["h3"]);
    }));
    let shard = take(&r, u64::MAX).unwrap();
    assert_eq!(shard.term, 5, "the newest commit is recorded");
    // Every try misses: given up after three.
    let r = rig(Holders::default());
    r.holders.misses.store(u64::MAX, Ordering::SeqCst);
    let e = take(&r, u64::MAX).unwrap_err();
    assert!(matches!(e, OnDisksError::Lost(0)), "{e}");
    for key in compact_keys(&r) {
        assert_eq!(object(&r.store, &key), None, "nothing landed: {key}");
    }
}
