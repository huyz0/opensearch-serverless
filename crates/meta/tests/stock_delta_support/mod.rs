//! The world the stock delta tests land in: a source repository of two
//! snapshots of one shard, and a bucket.
#![allow(dead_code)]

use std::sync::Arc;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, ByteRange, Emulator, SliceSource};
use oss_format::{
    CommitManifest, FileLocation, ShardRef, StockEnvelopeLimits, StockFile, StockNewFile,
    stock_blob_from_json, stock_checksum_string, stock_shard_snapshot_json,
};
use oss_meta::{
    CopyBuffers, DeltaTerm, Landed, RestoreError, SnapshotRestorer, StockLanding, StockShardCopy,
    StockSource,
};

pub const SOURCE: &str = "src/";
pub const DIR: &str = "src/indices/IDX/0/";

/// A Lucene file of `body` plus footer.
pub fn lucene(body: &[u8]) -> Vec<u8> {
    let mut file = body.to_vec();
    file.extend_from_slice(&[0xC0, 0x28, 0x93, 0xE8, 0, 0, 0, 0]);
    let crc = crc32fast::hash(&file);
    file.extend_from_slice(&u64::from(crc).to_be_bytes());
    file
}

pub fn put(store: &dyn BlobStore, key: &str, bytes: &[u8]) {
    store
        .put(key, &mut SliceSource::new(bytes), &mut [0u8; 64])
        .expect("put");
}

pub fn read(store: &dyn BlobStore, key: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    store
        .get(key, ByteRange::Full, &mut [0u8; 64], &mut |c: &[u8]| {
            out.extend_from_slice(c);
            Ok(())
        })
        .ok()
        .map(|_| out)
}

/// A file stored in the source under blob `blob`, restored as `physical`.
pub fn stored(src: &dyn BlobStore, blob: &str, physical: &str, body: &[u8]) -> StockFile {
    let bytes = lucene(body);
    put(src, &format!("{DIR}{blob}"), &bytes);
    let crc = u32::from_be_bytes(bytes[bytes.len().saturating_sub(4)..].try_into().unwrap());
    StockFile {
        name: blob.into(),
        physical_name: physical.into(),
        length: bytes.len() as u64,
        checksum: stock_checksum_string(crc),
        part_size: None,
        written_by: None,
        inline: None,
    }
}

/// Writes the shard listing of snapshot `uuid` naming `files`.
pub fn listing(src: &dyn BlobStore, uuid: &str, files: &[StockFile]) {
    let new: Vec<StockNewFile<'_>> = files
        .iter()
        .map(|f| StockNewFile {
            name: &f.name,
            physical_name: &f.physical_name,
            length: f.length,
            checksum: &f.checksum,
            written_by: "9.12.0",
        })
        .collect();
    let mut json = Vec::new();
    stock_shard_snapshot_json(uuid, 1, 0, 0, &new, &mut json).unwrap();
    let mut blob = Vec::new();
    stock_blob_from_json(
        &json,
        "snapshot",
        &StockEnvelopeLimits::default(),
        &mut blob,
    )
    .unwrap();
    put(src, &format!("{DIR}snap-{uuid}.dat"), &blob);
}

pub struct World {
    pub src: Arc<dyn BlobStore>,
    pub dst: Arc<dyn BlobStore>,
    /// Snapshot 1: `_0.cfs` (`__a`) and `_1.si` (`__b`).
    pub first: Vec<StockFile>,
    /// Snapshot 2: `_0.cfs` (`__a` again), `_1.si` under another blob
    /// (`__b2`, other bytes), and a new `_2.cfs` (`__c`).
    pub second: Vec<StockFile>,
}

pub fn world() -> World {
    let src: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let dst: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let a = stored(&*src, "__a", "_0.cfs", b"segment zero");
    let b = stored(&*src, "__b", "_1.si", b"info one");
    let b2 = stored(&*src, "__b2", "_1.si", b"info one, rewritten");
    let c = stored(&*src, "__c", "_2.cfs", b"segment two");
    let first = vec![a.clone(), b];
    let second = vec![a, b2, c];
    listing(&*src, "S1", &first);
    listing(&*src, "S2", &second);
    World {
        src,
        dst,
        first,
        second,
    }
}

/// A delta's term: `Ok` with the term, or the head's refusal; counts takes.
pub struct Term(pub Result<u64, &'static str>, pub std::cell::Cell<u32>);

impl Term {
    pub fn at(term: u64) -> Self {
        Self(Ok(term), std::cell::Cell::new(0))
    }
}

impl DeltaTerm for Term {
    fn take(&self, shard: u32) -> Result<u64, RestoreError> {
        self.1.set(self.1.get().saturating_add(1));
        self.0.map_err(|why| RestoreError::NoDelta { shard, why })
    }
}

pub fn land_as(
    w: &World,
    files: &[StockFile],
    snapshot_uuid: &str,
    term: &dyn DeltaTerm,
    keep_going: &dyn Fn() -> bool,
) -> Result<Landed, RestoreError> {
    let from = StockSource {
        store: &*w.src,
        prefix: SOURCE,
    };
    let copy = StockShardCopy {
        index_id: "IDX",
        shard: 0,
        files,
    };
    let (mut r, mut wr) = (vec![0u8; 4096], vec![0u8; 4096]);
    SnapshotRestorer::new(Arc::clone(&w.dst), "").land_stock_shard(
        &from,
        &copy,
        ("logs", "UUID"),
        StockLanding {
            snapshot_uuid,
            term,
        },
        &mut CopyBuffers {
            read: &mut r,
            write: &mut wr,
        },
        keep_going,
    )
}

pub fn land(
    w: &World,
    files: &[StockFile],
    snapshot: &str,
    term: u64,
) -> Result<Landed, RestoreError> {
    land_as(w, files, snapshot, &Term::at(term), &|| true)
}

pub fn to() -> ShardRef<'static> {
    ShardRef {
        index: "logs",
        uuid: "UUID",
        shard: 0,
    }
}

pub fn key_in(term: u64, name: &str) -> String {
    let dir = format!("t={term}");
    to().blob_key("", name, &FileLocation::Whole { term_dir: &dir })
        .unwrap()
        .0
}

pub fn state(w: &World) -> BlobState {
    BlobState::new(Arc::clone(&w.dst))
}

/// The manifest's bytes and generation.
pub fn manifest(w: &World) -> (Vec<u8>, u64) {
    let mut buf = vec![0u8; 4096];
    let read = state(w)
        .read(&to().manifest_key("").unwrap(), &mut buf)
        .unwrap()
        .unwrap();
    (buf[..read.len].to_vec(), read.generation)
}

pub fn record_key() -> String {
    format!("{}stock_landing", to().base_path("").unwrap())
}

pub fn record(w: &World) -> String {
    let mut buf = vec![0u8; 1024];
    let read = state(w).read(&record_key(), &mut buf).unwrap().unwrap();
    String::from_utf8(buf[..read.len].to_vec()).unwrap()
}

/// `(name, location, length)` of each file the manifest names.
pub fn files_of(w: &World) -> (u64, Vec<(String, String, u64)>) {
    let (bytes, _) = manifest(w);
    let m = CommitManifest::parse(&bytes).unwrap();
    let files = m
        .files()
        .iter()
        .map(|f| (f.name.to_string(), f.location.encode(), f.length.unwrap()))
        .collect();
    (m.term, files)
}

/// The manifest, the record, and whether anything is in container `t=5`.
pub fn untouched(w: &World) -> (Vec<u8>, String, bool) {
    let copied = ["_0.cfs", "_1.si", "_2.cfs"]
        .iter()
        .any(|name| read(&*w.dst, &key_in(5, name)).is_some());
    (manifest(w).0, record(w), copied)
}
