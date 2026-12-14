//! Which blobs a snapshot of a commit on node disks puts in the bucket,
//! and how its record names them. The writer's blob of a segment may carry
//! commit points (`segments_N`) a later commit no longer names, so the
//! take never writes at the writer's keys: each blob's files a commit
//! names go into a compact blob of their own, under a key in the same term
//! container that a digest of the writer's key and the files names. The
//! segment's own files and its commit points go into separate compact
//! blobs, so the segment's, whose files do not change while it lives, keeps
//! one key across takes and is put once.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use oss_format::{CommitManifest, FileLocation, ShardCapture, ShardRef, encode_segment_header};
use sha2::{Digest, Sha256};

use super::OnDisksError;

/// What a commit point's file name starts with.
const COMMIT_POINT: &str = "segments";
/// Hex digits of the digest a compact blob's name carries: 128 bits.
const DIGEST_HEX: usize = 32;

/// A part of a writer's blob: its term container, its name, and whether
/// it holds the commit points.
type PartOf<'a> = (&'a str, &'a str, bool);
/// A file of a part: its offset in the writer's blob, its name, its length.
type Placed<'a> = (u64, &'a str, u64);

/// One compact blob a take puts: its key, the writer's blob its files are
/// read from, its header, and its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDisksBlob {
    key: String,
    term_dir: String,
    name: String,
    source: String,
    header: Vec<u8>,
    /// Each file's name, offset in the writer's blob and length, in order.
    files: Vec<(String, u64, u64)>,
    /// Each file's length, in order.
    lengths: Vec<u64>,
}

impl OnDisksBlob {
    /// The compact blob's key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The key of the writer's blob the files are read from: the key the
    /// nodes holding them know it by.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The compact blob's length: its header and its files.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.header_len().saturating_add(self.run_len())
    }

    /// Whether the blob has no byte (never: a blob has a header).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn header(&self) -> &[u8] {
        &self.header
    }

    pub(super) fn header_len(&self) -> u64 {
        u64::try_from(self.header.len()).unwrap_or(u64::MAX)
    }

    pub(super) fn run_len(&self) -> u64 {
        self.files.iter().fold(0, |a, f| a.saturating_add(f.2))
    }

    /// Each file's offset in the writer's blob and length, in order.
    pub(super) fn ranges(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.files.iter().map(|f| (f.1, f.2))
    }

    /// Each file's length, in order.
    pub(super) fn lengths(&self) -> &[u64] {
        &self.lengths
    }
}

/// The compact blobs a commit on node disks needs, by key: each writer's
/// blob's named files split into the segment's own and the commit points,
/// each part in offset order behind a header encoded from it.
///
/// # Errors
///
/// [`OnDisksError::Unsupported`] when two files of one writer's blob
/// overlap; [`OnDisksError::Meta`] for a location no key can be made of.
pub fn blobs_of(
    base: &str,
    at: &ShardRef<'_>,
    manifest: &CommitManifest<'_>,
) -> Result<Vec<OnDisksBlob>, OnDisksError> {
    // ALLOC: one entry a file of the commit, at most MAX_FILES.
    let mut parts: BTreeMap<PartOf<'_>, Vec<Placed<'_>>> = BTreeMap::new();
    for file in manifest.files() {
        let FileLocation::OnDisks {
            term_dir,
            blob,
            offset,
            length,
        } = file.location
        else {
            continue;
        };
        if length == 0 {
            continue;
        }
        let point = file.name.starts_with(COMMIT_POINT);
        parts
            .entry((term_dir, blob, point))
            .or_default()
            .push((offset, &file.name, length));
    }
    // ALLOC: one entry a part, at most the commit's files.
    let mut blobs = Vec::with_capacity(parts.len());
    for ((term_dir, blob, _), mut files) in parts {
        files.sort_unstable();
        let first = files.first().map_or("", |f| f.1);
        let writers = FileLocation::OnDisks {
            term_dir,
            blob,
            offset: 0,
            length: 0,
        };
        let (source, _) = at.blob_key(base, first, &writers)?;
        let mut end = 0_u64;
        for (offset, name, length) in &files {
            if *offset < end {
                // ALLOC: refusal path; one message.
                return Err(OnDisksError::Unsupported(format!(
                    "[{name}] of blob [{source}] starts at {offset}, inside the file before it, which ends at {end}"
                )));
            }
            end = offset.saturating_add(*length);
        }
        // ALLOC: one pair a file of the part.
        let named: Vec<(&str, u64)> = files.iter().map(|(_, n, l)| (*n, *l)).collect();
        let header = encode_segment_header(&named)?;
        let name = compact_name(blob, &source, &files);
        let compact = FileLocation::Packed {
            term_dir,
            blob: &name,
            offset: 0,
            length: 0,
        };
        let (key, _) = at.blob_key(base, first, &compact)?;
        blobs.push(OnDisksBlob {
            key,
            // ALLOC: the term container's name, once a part.
            term_dir: term_dir.to_owned(),
            name,
            source,
            header,
            files: files
                .iter()
                // ALLOC: one entry a file of the part.
                .map(|(o, n, l)| ((*n).to_owned(), *o, *l))
                // ALLOC: the entries counted above.
                .collect(),
            // ALLOC: one length a file of the part.
            lengths: files.iter().map(|f| f.2).collect(),
        });
    }
    Ok(blobs)
}

/// The compact blob's name: the writer's blob's stem, `~`, and a digest of
/// the writer's key and each file's name, offset and length, then `.seg`.
/// The same files of the same blob always give the same name, and the
/// bytes under it never change.
fn compact_name(blob: &str, source: &str, files: &[(u64, &str, u64)]) -> String {
    let mut digest = Sha256::new();
    digest.update(source.as_bytes());
    for (offset, name, length) in files {
        digest.update([0]);
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update(offset.to_le_bytes());
        digest.update(length.to_le_bytes());
    }
    let stem = blob.strip_suffix(".seg").unwrap_or(blob);
    // ALLOC: one name, the stem plus 37 bytes.
    let mut name = String::with_capacity(stem.len().saturating_add(DIGEST_HEX).saturating_add(5));
    name.push_str(stem);
    name.push('~');
    for byte in digest.finalize().iter().take(DIGEST_HEX / 2) {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".seg");
    name
}

/// The record's entry for a commit whose compact blobs are in the bucket:
/// each file on node disks named by its range of its compact blob, in the
/// `Packed` form; a zero-length one by its own location in that form.
#[must_use]
pub fn bucketed_capture(
    shard: u32,
    manifest: &CommitManifest<'_>,
    blobs: &[OnDisksBlob],
) -> ShardCapture {
    // ALLOC: one entry a file of the compact blobs, at most MAX_FILES.
    let mut placed: BTreeMap<&str, (&OnDisksBlob, u64)> = BTreeMap::new();
    for blob in blobs {
        let mut at = blob.header_len();
        for (name, _, length) in &blob.files {
            placed.insert(name, (blob, at));
            at = at.saturating_add(*length);
        }
    }
    let files = manifest.files();
    let location = |name: &str, l: &FileLocation<'_>| match *l {
        FileLocation::OnDisks {
            term_dir,
            blob,
            offset,
            length,
        } => match placed.get(name) {
            Some((compact, at)) if length > 0 => FileLocation::Packed {
                term_dir: &compact.term_dir,
                blob: &compact.name,
                offset: *at,
                length,
            }
            .encode(),
            _ => FileLocation::Packed {
                term_dir,
                blob,
                offset,
                length,
            }
            .encode(),
        },
        other => other.encode(),
    };
    ShardCapture {
        shard,
        term: manifest.term,
        // ALLOC: one entry a file, at most MAX_FILES.
        files: files
            .iter()
            .map(|f| (f.name.to_string(), location(&f.name, &f.location)))
            // ALLOC: the entries counted above.
            .collect(),
        // ALLOC: the entries counted above.
        lengths: files
            .iter()
            .filter_map(|f| f.length.map(|n| (f.name.to_string(), n)))
            // ALLOC: the entries counted above.
            .collect(),
    }
}
