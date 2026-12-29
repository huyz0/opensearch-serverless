//! A release's copy of one shard from the stock members' base to this
//! cluster's; compiled only under `#[cfg(test)]` from the parent module.

use std::cell::Cell;

use oss_blob::{BlobResult, ByteRange, ChunkSource, Emulator, S3Op, SliceSource};
use oss_format::{FileLocation, encode_manifest};

use super::*;

const FROM: &str = "stock/";
const TO: &str = "route/";
const AT: (&str, &str, u32) = ("logs", "Ju1", 0);

/// `body` as a Lucene file: the bytes, then a footer whose CRC covers all
/// but its last eight bytes.
fn lucene(body: &[u8]) -> Vec<u8> {
    let mut file = body.to_vec();
    file.extend_from_slice(&[0xC0, 0x28, 0x93, 0xE8, 0, 0, 0, 0]);
    let crc = crc32fast::hash(&file);
    file.extend_from_slice(&u64::from(crc).to_be_bytes());
    file
}

fn put(store: &Emulator, key: &str, bytes: &[u8]) {
    store
        .put(key, &mut SliceSource::new(bytes), &mut vec![0u8; 1 << 16])
        .unwrap();
}

fn get(store: &Emulator, key: &str) -> Vec<u8> {
    let mut got = Vec::new();
    let mut sink = |chunk: &[u8]| -> BlobResult<()> {
        got.extend_from_slice(chunk);
        Ok(())
    };
    store
        .get(key, ByteRange::Full, &mut vec![0u8; 1 << 16], &mut sink)
        .unwrap();
    got
}

fn shard() -> ShardRef<'static> {
    ShardRef {
        index: AT.0,
        uuid: AT.1,
        shard: AT.2,
    }
}

/// A member's shard under the stock base at term 3: `_0.cfs` whole and
/// `_0.si` in a node pack after eight bytes of another file, as a member
/// publishes.
fn member_shard(store: &Emulator) -> (Vec<u8>, Vec<u8>) {
    let cfs = lucene(b"compound segment bytes");
    let si = lucene(b"segment info");
    let at = shard();
    let (key, _) = at
        .blob_key(FROM, "_0.cfs", &FileLocation::Whole { term_dir: "t=3" })
        .unwrap();
    put(store, &key, &cfs);
    let packed = FileLocation::NodePacked {
        node: "rust-1",
        epoch: 2,
        ordinal: 5,
        offset: 8,
        length: u64::try_from(si.len()).unwrap(),
    };
    let (key, _) = at.blob_key(FROM, "_0.si", &packed).unwrap();
    let mut pack = b"another!".to_vec();
    pack.extend_from_slice(&si);
    put(store, &key, &pack);
    let entries = [
        ManifestEntry {
            name: "_0.cfs",
            location: FileLocation::Whole { term_dir: "t=3" }.encode(),
            length: u64::try_from(cfs.len()).unwrap(),
        },
        ManifestEntry {
            name: "_0.si",
            location: packed.encode(),
            length: u64::try_from(si.len()).unwrap(),
        },
    ];
    let commit =
        oss_format::encode_manifest_with_docs(3, Some("rust-1"), &entries, 7, 2, None, Some(5));
    publish(store, &commit.unwrap());
    (cfs, si)
}

/// Sets the member shard's commit register to `manifest`.
fn publish(store: &Emulator, manifest: &[u8]) {
    let key = shard().manifest_key(FROM).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    match store.read_register(&key, &mut buf).unwrap() {
        Some(read) => {
            store
                .swap_register(&key, read.generation, manifest)
                .unwrap();
        }
        None => {
            store.create_register(&key, manifest).unwrap();
        }
    }
}

fn copier(store: &Arc<Emulator>) -> ReleaseCopy {
    let store: Arc<dyn BlobStore> = Arc::clone(store) as Arc<dyn BlobStore>;
    ReleaseCopy::new(store, FROM, TO).unwrap()
}

fn copy(store: &Arc<Emulator>, cancel: &dyn Fn() -> bool) -> Result<CopiedShard, RestoreError> {
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    copier(store).copy_shard(
        AT,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        cancel,
    )
}

/// The manifest landed under this cluster's base.
fn landed(store: &Emulator) -> Option<Vec<u8>> {
    let key = shard().manifest_key(TO).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = store.read_register(&key, &mut buf).unwrap()?;
    Some(buf[..read.len].to_vec())
}

fn exists(store: &Emulator, name: &str) -> bool {
    let (key, _) = shard()
        .blob_key(TO, name, &FileLocation::Whole { term_dir: "t=1" })
        .unwrap();
    store.head(&key).unwrap().is_some()
}

fn copied(store: &Emulator, name: &str) -> Vec<u8> {
    let (key, _) = shard()
        .blob_key(TO, name, &FileLocation::Whole { term_dir: "t=1" })
        .unwrap();
    get(store, &key)
}

#[test]
fn every_file_is_copied_whole_into_the_first_term_and_the_manifest_lands_with_no_list() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    let (cfs, si) = member_shard(&store);
    let before: Vec<u64> = S3Op::ALL
        .iter()
        .map(|op| store.meter().count(*op))
        .collect();
    let done = copy(&store, &|| false).unwrap();
    assert_eq!(
        done,
        CopiedShard {
            files: 2,
            bytes: u64::try_from(cfs.len().saturating_add(si.len())).unwrap(),
            moved: 0,
            landed: true,
        }
    );
    let spent = |op: S3Op| {
        let at = S3Op::ALL.iter().position(|o| *o == op).unwrap();
        store.meter().count(op).saturating_sub(before[at])
    };
    // One ranged GET for each 16-byte buffer of each file.
    let gets = cfs.len().div_ceil(16).saturating_add(si.len().div_ceil(16));
    assert_eq!(spent(S3Op::GetRange), u64::try_from(gets).unwrap());
    assert_eq!(spent(S3Op::List), 0, "no LIST");
    assert_eq!(spent(S3Op::Delete), 0);
    assert_eq!(copied(&store, "_0.cfs"), cfs);
    assert_eq!(copied(&store, "_0.si"), si);
    let manifest = landed(&store).expect("landed");
    let manifest = CommitManifest::parse(&manifest).unwrap();
    assert_eq!(manifest.term, 1);
    assert!(manifest.writer.is_none());
    assert_eq!(manifest.wal_ordinal, -1);
    assert_eq!(
        manifest.stage_sequence, -1,
        "the member's staging is not carried"
    );
    for file in manifest.files() {
        assert_eq!(file.location, FileLocation::Whole { term_dir: "t=1" });
    }
    assert_eq!(manifest.files().len(), 2);
    assert_eq!(manifest.docs, 5, "the commit's document count is kept");
}

#[test]
fn a_commit_that_moves_during_the_copy_is_followed_copying_only_what_it_adds() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    let (cfs, _) = member_shard(&store);
    // A merge publishes while the first pass copies: `_1.cfs` replaces `_0.si`.
    let merged = lucene(b"merged segment");
    let (key, _) = shard()
        .blob_key(FROM, "_1.cfs", &FileLocation::Whole { term_dir: "t=3" })
        .unwrap();
    put(&store, &key, &merged);
    let next = encode_manifest(
        3,
        Some("rust-1"),
        &[
            ManifestEntry {
                name: "_0.cfs",
                location: FileLocation::Whole { term_dir: "t=3" }.encode(),
                length: u64::try_from(cfs.len()).unwrap(),
            },
            ManifestEntry {
                name: "_1.cfs",
                location: FileLocation::Whole { term_dir: "t=3" }.encode(),
                length: u64::try_from(merged.len()).unwrap(),
            },
        ],
        8,
        3,
    )
    .unwrap();
    let asked = Cell::new(0u32);
    let merge = || {
        asked.set(asked.get().saturating_add(1));
        if asked.get() == 1 {
            publish(&store, &next);
        }
        false
    };
    let done = copy(&store, &merge).unwrap();
    assert_eq!(done.moved, 1);
    assert_eq!(
        done.files, 3,
        "two files, then only the one the merge added"
    );
    let manifest = landed(&store).expect("landed");
    let manifest = CommitManifest::parse(&manifest).unwrap();
    let names: Vec<&str> = manifest.files().iter().map(|f| f.name.as_ref()).collect();
    assert_eq!(names, ["_0.cfs", "_1.cfs"], "the moved commit lands");
    assert_eq!(copied(&store, "_1.cfs"), merged);
    assert!(
        !exists(&store, "_0.si"),
        "a file only the earlier commit named is deleted"
    );
}

#[test]
fn a_file_that_fails_its_footer_checksum_lands_nothing() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    let (mut cfs, _) = member_shard(&store);
    cfs[0] ^= 0xFF;
    let (key, _) = shard()
        .blob_key(FROM, "_0.cfs", &FileLocation::Whole { term_dir: "t=3" })
        .unwrap();
    put(&store, &key, &cfs);
    let err = copy(&store, &|| false).unwrap_err();
    assert!(matches!(err, RestoreError::Blob(_)), "{err}");
    assert!(landed(&store).is_none());
    assert!(
        !exists(&store, "_0.cfs"),
        "refused as it streamed, never stored"
    );
}

#[test]
fn a_shard_this_cluster_already_holds_is_a_conflict() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    member_shard(&store);
    store
        .create_register(&shard().manifest_key(TO).unwrap(), b"{}")
        .unwrap();
    let puts = store.meter().count(S3Op::Put);
    let gets = store.meter().count(S3Op::GetRange);
    let err = copy(&store, &|| false).unwrap_err();
    assert!(matches!(err, RestoreError::Conflict { shard: 0 }), "{err}");
    assert_eq!(store.meter().count(S3Op::Put), puts, "nothing copied first");
    assert_eq!(store.meter().count(S3Op::GetRange), gets);
}

#[test]
fn a_shard_never_published_is_empty_and_a_cancelled_copy_lands_nothing() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    let done = copy(&store, &|| false).unwrap();
    assert!(!done.landed && done.files == 0, "{done:?}");
    assert!(landed(&store).is_none());
    member_shard(&store);
    let err = copy(&store, &|| true).unwrap_err();
    assert!(matches!(err, RestoreError::Cancelled), "{err}");
    assert!(landed(&store).is_none());
}

#[test]
fn a_landed_shard_is_seen_and_reclaimed_manifest_and_files_with_one_list() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    member_shard(&store);
    let copier = copier(&store);
    let mut buf = vec![0u8; 1 << 16];
    assert!(!copier.landed(AT, &mut buf).unwrap());
    assert!(copy(&store, &|| false).unwrap().landed);
    assert!(copier.landed(AT, &mut buf).unwrap());
    assert!(
        copier.landed(AT, &mut [0u8; 4]).unwrap(),
        "too large to read is there"
    );
    let lists = store.meter().count(S3Op::List);
    copier.reclaim(AT).unwrap();
    assert_eq!(store.meter().count(S3Op::List), lists.saturating_add(1));
    assert!(!copier.landed(AT, &mut buf).unwrap());
    assert!(landed(&store).is_none());
    assert!(!exists(&store, "_0.cfs") && !exists(&store, "_0.si"));
    // What the member published is untouched, so the copy lands again.
    assert!(copy(&store, &|| false).unwrap().landed);
    copier.reclaim(AT).unwrap();
    copier.reclaim(AT).unwrap();
}

/// A cancel check that, on the first file of each pass, publishes the
/// member shard's commit again: a new ordinal, and when `files` a new file
/// too, until it has done so `times` times. A pass asks once a file of
/// the commit it copies, so the commit moves exactly once a pass.
fn churn<'a>(store: &'a Emulator, files: bool, times: u32) -> impl Fn() -> bool + 'a {
    let key = shard().manifest_key(FROM).unwrap();
    let count = Cell::new(0u32);
    let left = Cell::new(0usize);
    move || {
        if left.get() > 0 {
            left.set(left.get().saturating_sub(1));
            return false;
        }
        let mut buf = vec![0u8; 1 << 16];
        let read = store.read_register(&key, &mut buf).unwrap().unwrap();
        let held = CommitManifest::parse(&buf[..read.len]).unwrap();
        left.set(held.files().len().saturating_sub(1));
        if count.get() >= times {
            return false;
        }
        count.set(count.get().saturating_add(1));
        let mut entries: Vec<ManifestEntry<'_>> = held
            .files()
            .iter()
            .map(|f| ManifestEntry {
                name: f.name.as_ref(),
                location: f.location.encode(),
                length: f.length.unwrap(),
            })
            .collect();
        let name = format!("_m{}.cfs", count.get());
        let body = lucene(name.as_bytes());
        if files {
            let whole = FileLocation::Whole { term_dir: "t=3" };
            let (k, _) = shard().blob_key(FROM, &name, &whole).unwrap();
            put(store, &k, &body);
            entries.push(ManifestEntry {
                name: &name,
                location: whole.encode(),
                length: u64::try_from(body.len()).unwrap(),
            });
        }
        let ordinal = i64::from(count.get()).saturating_add(100);
        let next = encode_manifest(3, Some("rust-1"), &entries, ordinal, 1).unwrap();
        store.swap_register(&key, read.generation, &next).unwrap();
        false
    }
}

#[test]
fn a_commit_whose_files_keep_changing_is_given_up_after_eight_moves() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    member_shard(&store);
    for times in [8, u32::MAX] {
        let store = Arc::new(Emulator::new(1 << 22, 1));
        member_shard(&store);
        let err = copy(&store, &churn(&store, true, times)).unwrap_err();
        assert!(matches!(err, RestoreError::Unsupported(_)), "{err}");
        assert!(landed(&store).is_none());
    }
    // Seven moves are followed: the copy lands the eighth commit.
    let store = Arc::new(Emulator::new(1 << 22, 1));
    member_shard(&store);
    let done = copy(&store, &churn(&store, true, 7)).unwrap();
    assert_eq!(done.moved, 7);
    assert!(done.landed);
}

#[test]
fn a_commit_republished_with_the_same_files_lands_without_counting_a_move() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    member_shard(&store);
    let done = copy(&store, &churn(&store, false, 3)).unwrap();
    assert_eq!((done.moved, done.files), (0, 2));
    assert!(done.landed);
}

#[test]
fn a_file_that_moves_to_another_location_is_copied_again() {
    let store = Arc::new(Emulator::new(1 << 22, 1));
    let (cfs, si) = member_shard(&store);
    // The member repacks `_0.si` whole into term 4 while the copy runs.
    let whole4 = FileLocation::Whole { term_dir: "t=4" };
    let (k, _) = shard().blob_key(FROM, "_0.si", &whole4).unwrap();
    put(&store, &k, &si);
    let next = encode_manifest(
        4,
        Some("rust-1"),
        &[
            ManifestEntry {
                name: "_0.cfs",
                location: FileLocation::Whole { term_dir: "t=3" }.encode(),
                length: u64::try_from(cfs.len()).unwrap(),
            },
            ManifestEntry {
                name: "_0.si",
                location: whole4.encode(),
                length: u64::try_from(si.len()).unwrap(),
            },
        ],
        1,
        1,
    )
    .unwrap();
    let asked = Cell::new(0u32);
    let repack = || {
        asked.set(asked.get().saturating_add(1));
        if asked.get() == 1 {
            publish(&store, &next);
        }
        false
    };
    let done = copy(&store, &repack).unwrap();
    assert_eq!((done.moved, done.files), (1, 3), "_0.si copied again");
    assert_eq!(copied(&store, "_0.si"), si);
}

#[test]
fn overlapping_bases_are_refused() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    for (from, to) in [("a/", "a/"), ("a/", "a/b/"), ("a/b/", "a/")] {
        assert!(
            ReleaseCopy::new(Arc::clone(&store), from, to).is_err(),
            "{from} {to}"
        );
    }
}

#[test]
fn a_retried_body_is_checked_from_its_start() {
    let store = Arc::new(Emulator::new(1 << 20, 1));
    let file = lucene(b"some bytes to check twice");
    put(&store, "f", &file);
    let length = u64::try_from(file.len()).unwrap();
    let mut scratch = vec![0u8; 16];
    let mut body = Checked {
        check: StockFileCheck::measured(length, 0).unwrap(),
        inner: RangedSource {
            store: &StoreRanges(store.as_ref()),
            key: "f",
            start: 0,
            length,
            done: 0,
            scratch: &mut scratch,
        },
    };
    let mut buf = vec![0u8; 8];
    assert_eq!(body.fill(&mut buf).unwrap(), 8);
    body.rewind().unwrap();
    let mut got = 0usize;
    loop {
        let n = body.fill(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        got = got.saturating_add(n);
    }
    assert_eq!(got, file.len());
}
