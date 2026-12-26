//! The segments of a shard's live commit, from the file names and lengths
//! its manifest records. Read for `_cat/segments` and index `_stats`, one
//! register GET a shard (a bucketed member's from its bucket's manifest),
//! nothing else.

use std::collections::BTreeMap;

use oss_format::{CommitManifest, ShardRef, bucket_manifest_key, parse_bucket_member};

use crate::descriptors::DescriptorStore;
use crate::error::MetaError;

/// One segment of a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentSummary {
    /// Its name, `_0`.
    pub name: String,
    /// Its generation: the name's base-36 number.
    pub generation: u64,
    /// The bytes of its files; none when a length is not recorded.
    pub bytes: Option<u64>,
    /// Whether it is written as a compound file (`.cfs`).
    pub compound: bool,
}

/// A commit's segments, in generation order, and its live documents when
/// the manifest records them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitSegments {
    /// The segments.
    pub segments: Vec<SegmentSummary>,
    /// The commit's live documents.
    pub docs: Option<u64>,
    /// The bytes of every file of the commit, `segments_N` too, as
    /// `commit_bytes` sums them; none when a length is not recorded.
    pub bytes: Option<u64>,
}

impl CommitSegments {
    /// The segments of the commit `manifest` holds, a register's value.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a manifest that does not parse.
    pub fn of_manifest(manifest: &[u8]) -> Result<Self, MetaError> {
        Ok(segments_of(&CommitManifest::parse(manifest)?))
    }
}

impl DescriptorStore {
    /// The segments of the live commit of shard `shard` of index `name` (its
    /// `uuid`, in `bucket` when it is a bucket's member), read through `buf`:
    /// none for a shard that has published nothing or a member not in the
    /// bucket the record names.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the register cannot be read (or does not fit
    /// `buf`), [`MetaError::Format`] for a manifest that does not parse.
    pub fn commit_segments(
        &self,
        name: &str,
        uuid: &str,
        bucket: Option<&str>,
        shard: u32,
        buf: &mut [u8],
    ) -> Result<Option<CommitSegments>, MetaError> {
        let Some(bucket) = bucket else {
            let at = ShardRef {
                index: name,
                uuid,
                shard,
            };
            let key = at.manifest_key(&self.base)?;
            let Some(read) = self.state.read(&key, buf)? else {
                return Ok(None);
            };
            let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
            return Ok(Some(segments_of(&manifest)));
        };
        let key = bucket_manifest_key(&self.base, bucket)?;
        let Some(read) = self.state.read(&key, buf)? else {
            return Ok(None);
        };
        // ALLOC: the member's commit, at most the register's size, one a read.
        let entry = parse_bucket_member(buf.get(..read.len).unwrap_or_default(), uuid)?;
        let Some(commit) = entry
            .member
            .filter(|_| entry.bucket == bucket)
            .and_then(|m| m.commit)
        else {
            return Ok(None);
        };
        Ok(Some(segments_of(&CommitManifest::parse(&commit)?)))
    }
}

/// The segment a Lucene file belongs to: `_0` of `_0.cfs`, `_0_1.liv` and
/// `_0_Lucene90_0.doc`; none for a commit-wide file (`segments_N`).
fn segment_of(file: &str) -> Option<&str> {
    let rest = file.strip_prefix('_')?;
    let end = rest.find(['_', '.']).unwrap_or(rest.len());
    let digits = rest.get(..end).filter(|d| !d.is_empty())?;
    file.get(..digits.len().saturating_add(1))
}

/// The manifest's segments, their files' lengths summed.
fn segments_of(manifest: &CommitManifest<'_>) -> CommitSegments {
    // ALLOC: one entry a segment, bounded by the manifest's files.
    let mut by_generation: BTreeMap<u64, SegmentSummary> = BTreeMap::new();
    for file in manifest.files() {
        let Some(name) = segment_of(&file.name) else {
            continue;
        };
        let Ok(generation) = u64::from_str_radix(name.get(1..).unwrap_or_default(), 36) else {
            continue;
        };
        let segment = by_generation
            .entry(generation)
            .or_insert_with(|| SegmentSummary {
                // ALLOC: a segment's name, a few bytes.
                name: name.to_owned(),
                generation,
                bytes: Some(0),
                compound: false,
            });
        segment.bytes = segment
            .bytes
            .zip(file.length)
            .map(|(sum, n)| sum.saturating_add(n));
        segment.compound |= file.name.ends_with(".cfs");
    }
    // ALLOC: the segments, as above.
    let segments = by_generation.into_values().collect();
    CommitSegments {
        segments,
        docs: u64::try_from(manifest.docs).ok(),
        bytes: crate::commit_bytes::summed(manifest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_format::{FileLocation, ManifestEntry, encode_manifest_with_docs};

    #[test]
    fn files_group_into_their_segments() {
        assert_eq!(segment_of("_0.cfs"), Some("_0"));
        assert_eq!(segment_of("_a_1.liv"), Some("_a"));
        assert_eq!(segment_of("_12_Lucene90_0.doc"), Some("_12"));
        assert_eq!(segment_of("segments_3"), None);
        assert_eq!(segment_of("_.si"), None);
        let files = [
            ("_b.si", 5),
            ("segments_2", 50),
            ("_1.cfs", 90),
            ("_1.si", 10),
        ];
        let entries: Vec<ManifestEntry<'_>> = files
            .iter()
            .map(|(name, length)| ManifestEntry {
                name,
                location: FileLocation::Whole { term_dir: "t=1" }.encode(),
                length: *length,
            })
            .collect();
        let value =
            encode_manifest_with_docs(1, None, &entries, -1, -1, None, Some(4)).expect("manifest");
        let got = segments_of(&CommitManifest::parse(&value).expect("parses"));
        assert_eq!(CommitSegments::of_manifest(&value).expect("parses"), got);
        assert!(CommitSegments::of_manifest(b"not a manifest").is_err());
        assert_eq!(got.docs, Some(4));
        assert_eq!(got.bytes, Some(155), "segments_N counted too");
        assert_eq!(
            got.segments,
            [
                SegmentSummary {
                    name: "_1".into(),
                    generation: 1,
                    bytes: Some(100),
                    compound: true
                },
                SegmentSummary {
                    name: "_b".into(),
                    generation: 11,
                    bytes: Some(5),
                    compound: false
                },
            ]
        );
    }
}
