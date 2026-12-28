//! A commit's files as peer recovery compares them: `Store.MetadataSnapshot`
//! (`loadMetadata`) and `MetadataSnapshot.recoveryDiff`, ported from
//! `index/store/Store.java` at 3.10.0.

use std::collections::BTreeMap;

use lucene_index::segment_info::parse_for_commit;
use lucene_index::segment_infos::{SegmentInfos, parse, read_latest};
use lucene_store::Directory;
use lucene_store::codec_util::retrieve_checksum;
use oss_stock_wire::gateway::store::{MetadataSnapshot, StoreFileMetadata};

use crate::engine::EngineError;

/// `hashFile`'s bound: at most this many leading bytes are a file's hash.
const HASH_LIMIT: usize = 1024 * 1024;
/// `CodecUtil.footerLength()`.
const FOOTER_LENGTH: usize = 16;
/// The Lucene version `loadMetadata` names a commit of no segments by:
/// `Version.CURRENT.minimumIndexCompatibilityVersion().luceneVersion`, 3.10.0's
/// 2.0.0, which shipped Lucene 9.1.0.
const EMPTY_COMMIT_VERSION: Version = (9, 1, 0);

/// A Lucene version as major, minor and bugfix, ordered.
type Version = (i32, i32, i32);

/// The metadata of the newest commit in `dir`, or `None` when it holds no
/// commit (`IndexNotFoundException`, which Java reads as an empty snapshot).
///
/// # Errors
///
/// A commit or file that does not read, or a file whose footer is corrupt.
pub fn last_commit_metadata(dir: &dyn Directory) -> Result<Option<MetadataSnapshot>, EngineError> {
    let names = dir.list_all().map_err(engine)?;
    if !names.iter().any(|n| n.starts_with("segments_")) {
        return Ok(None);
    }
    let infos = read_latest(dir).map_err(corrupt)?;
    commit_metadata(dir, &infos).map(Some)
}

/// The metadata of the commit `segments_file` in `dir`.
///
/// # Errors
///
/// As [`last_commit_metadata`].
pub fn metadata_of(
    dir: &dyn Directory,
    segments_file: &str,
) -> Result<MetadataSnapshot, EngineError> {
    let generation = lucene_store::directory::generation_from_segments_file_name(segments_file)
        .map_err(corrupt)?;
    let bytes = dir.open(segments_file).map_err(engine)?;
    let infos = parse(&bytes, generation).map_err(corrupt)?;
    commit_metadata(dir, &infos)
}

/// `loadMetadata(SegmentInfos, Directory, Logger)`: every file of the commit
/// with its length, footer checksum and writing version; `.si` and
/// `segments_N` files also carry their first 1 MiB as hash, after their whole
/// checksum is verified.
///
/// # Errors
///
/// As [`last_commit_metadata`].
pub fn commit_metadata(
    dir: &dyn Directory,
    infos: &SegmentInfos,
) -> Result<MetadataSnapshot, EngineError> {
    let mut files: BTreeMap<String, StoreFileMetadata> = BTreeMap::new();
    let mut max_version: Option<Version> = infos
        .min_segment_lucene_version
        .map(|v| (v.major, v.minor, v.bugfix));
    let mut num_docs: i64 = 0;
    for sci in &infos.segments {
        let si_bytes = dir
            .open(&format!("{}.si", sci.segment_name))
            .map_err(engine)?;
        let si = parse_for_commit(&si_bytes, sci).map_err(corrupt)?;
        let version = (si.version.major, si.version.minor, si.version.bugfix);
        if max_version.is_none_or(|m| version >= m) {
            max_version = Some(version);
        }
        // `Lucene.getNumDocs`: max doc less deletes and soft deletes.
        num_docs = num_docs
            .saturating_add(i64::from(si.doc_count))
            .saturating_sub(i64::from(sci.del_count))
            .saturating_sub(i64::from(sci.soft_del_count));
        for name in sci.files(&si.files) {
            let hashed = name.ends_with(".si");
            let md = file_metadata(dir, &name, version, hashed)?;
            files.insert(name, md);
        }
    }
    let segments =
        lucene_store::directory::segments_file_name(infos.generation).ok_or_else(|| {
            EngineError::Corrupted(format!(
                "no segments file for generation {}",
                infos.generation
            ))
        })?;
    let md = file_metadata(
        dir,
        &segments,
        max_version.unwrap_or(EMPTY_COMMIT_VERSION),
        true,
    )?;
    files.insert(segments, md);
    Ok(MetadataSnapshot {
        files: files.into_values().collect(),
        commit_user_data: infos.user_data.clone(),
        num_docs,
    })
}

/// `checksumFromLuceneFile`.
fn file_metadata(
    dir: &dyn Directory,
    name: &str,
    version: Version,
    hashed: bool,
) -> Result<StoreFileMetadata, EngineError> {
    let bytes = dir.open(name).map_err(engine)?;
    let len = bytes.len();
    if len < FOOTER_LENGTH {
        return Err(EngineError::Corrupted(format!(
            "Can't retrieve checksum from file: {name} file length must be >= {FOOTER_LENGTH} but was: {len}"
        )));
    }
    let stored =
        retrieve_checksum(&bytes).map_err(|e| EngineError::Corrupted(format!("{name}: {e}")))?;
    let mut hash = Vec::new();
    if hashed {
        // `LuceneVerifyingIndexInput.verify`: the whole file's CRC is its footer's.
        let body = bytes.get(..len.saturating_sub(8)).unwrap_or_default();
        let actual = u64::from(crc32fast::hash(body));
        if actual != stored {
            return Err(EngineError::Corrupted(format!(
                "checksum failed (hardware problem?) : expected={} actual={} (resource={name})",
                digest(stored),
                digest(actual)
            )));
        }
        // ALLOC: at most `HASH_LIMIT` bytes, of `.si` and `segments_N` files only.
        hash = bytes
            .get(..len.min(HASH_LIMIT))
            .unwrap_or_default()
            .to_vec();
    }
    Ok(StoreFileMetadata {
        name: name.to_owned(),
        length: i64::try_from(len).unwrap_or(i64::MAX),
        checksum: digest(stored),
        written_by: format!("{}.{}.{}", version.0, version.1, version.2),
        hash,
    })
}

/// `Store.digestToString`: `Long.toString(digest, 36)`.
pub fn digest(value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if value == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::with_capacity(13);
    let mut v = value;
    while v > 0 {
        let d = usize::try_from(v % 36).unwrap_or(0);
        out.push(DIGITS.get(d).copied().unwrap_or(b'0'));
        v /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `StoreFileMetadata.isSame`: equal length, checksum and hash.
pub fn is_same(a: &StoreFileMetadata, b: &StoreFileMetadata) -> bool {
    a.length == b.length && a.checksum == b.checksum && a.hash == b.hash
}

/// `Store.RecoveryDiff`: the source's files against the target's.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecoveryDiff {
    /// In both, the same, with every file of their group the same.
    pub identical: Vec<StoreFileMetadata>,
    /// In both but different, or the same in a group where one differs.
    pub different: Vec<StoreFileMetadata>,
    /// Only in the source.
    pub missing: Vec<StoreFileMetadata>,
}

/// `MetadataSnapshot.recoveryDiff`: `source`'s files grouped per segment and
/// per commit (`segments_N`, `.liv`, `.del`); a group is identical only when
/// all of it is.
pub fn recovery_diff(source: &MetadataSnapshot, target: &MetadataSnapshot) -> RecoveryDiff {
    let theirs: BTreeMap<&str, &StoreFileMetadata> =
        target.files.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut groups: BTreeMap<&str, Vec<&StoreFileMetadata>> = BTreeMap::new();
    let mut per_commit: Vec<&StoreFileMetadata> = Vec::new();
    for f in &source.files {
        let segment = segment_name(&f.name);
        let ext = f.name.rsplit_once('.').map(|(_, e)| e);
        if segment == "segments" || ext == Some("del") || ext == Some("liv") {
            per_commit.push(f);
        } else {
            groups.entry(segment).or_default().push(f);
        }
    }
    let mut diff = RecoveryDiff::default();
    for group in groups.into_values().chain(std::iter::once(per_commit)) {
        let mut same = Vec::new();
        let mut consistent = true;
        for f in group {
            match theirs.get(f.name.as_str()) {
                None => {
                    consistent = false;
                    diff.missing.push(f.clone());
                }
                Some(t) if !is_same(t, f) => {
                    consistent = false;
                    diff.different.push(f.clone());
                }
                Some(_) => same.push(f.clone()),
            }
        }
        if consistent {
            diff.identical.extend(same);
        } else {
            diff.different.extend(same);
        }
    }
    diff
}

/// `IndexFileNames.parseSegmentName`: up to the first `.` or `_` after the
/// leading character.
fn segment_name(name: &str) -> &str {
    let end = name
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '.' || *c == '_')
        .map_or(name.len(), |(i, _)| i);
    name.get(..end).unwrap_or(name)
}

fn engine(e: impl std::fmt::Display) -> EngineError {
    EngineError::Engine(e.to_string())
}

fn corrupt(e: impl std::fmt::Display) -> EngineError {
    EngineError::Corrupted(e.to_string())
}

#[cfg(test)]
mod tests;
