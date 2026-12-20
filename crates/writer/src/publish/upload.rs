//! Putting a commit's fresh files into the store: a file of its own, or a
//! segment's files as one blob.

use std::collections::{BTreeMap, BTreeSet};

use lucene_store::Directory;
use oss_blob::CreateOutcome;
use oss_format::{FileLocation, encode_segment_header, segment_blob_order};

use super::PublishError;
use super::blob::SegmentBlob;
use super::names::segment_name;
use super::packed::Packable;
use super::publisher::ShardPublisher;
use super::register::Known;
use crate::boot_clock::BootInstant;
use crate::pack::Part;

/// The buffer a blob's PUT streams through.
const IO_BUF_BYTES: usize = 64 * 1024;

impl ShardPublisher {
    pub(super) fn put_whole(
        &self,
        term_dir: &str,
        name: &str,
        on_disks: bool,
        uploaded: &mut BTreeMap<String, Known>,
        entries: &mut BTreeMap<String, Known>,
    ) -> Result<(), PublishError> {
        let location = if on_disks {
            // Nothing to hold: the form only tells a reader there is no object.
            FileLocation::OnDisks {
                term_dir,
                blob: name,
                offset: 0,
                length: 0,
            }
            .encode()
        } else {
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            let key = format!("{}{term_dir}/{name}", self.base);
            self.store
                .put(&key, &mut oss_blob::SliceSource::new(&[]), &mut [0u8; 1])?;
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            term_dir.to_owned()
        };
        let known = Known {
            location,
            length: 0,
        };
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        uploaded.insert(name.to_owned(), known.clone());
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        entries.insert(name.to_owned(), known);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn put_segment(
        &mut self,
        dir: &dyn Directory,
        term_dir: &str,
        segment: &str,
        plain: &str,
        taken: bool,
        group: &mut [(&str, u64)],
        now_millis: u64,
        uploaded: &mut BTreeMap<String, Known>,
        entries: &mut BTreeMap<String, Known>,
        blobs: &mut Vec<String>,
    ) -> Result<(), PublishError> {
        segment_blob_order(group);
        let header = encode_segment_header(group)?;
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut parts = Vec::with_capacity(group.len());
        for (name, length) in group.iter() {
            let input = dir
                .open(name)
                // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                .map_err(|e| PublishError::Directory(format!("{name}: {e}")))?;
            if u64::try_from(input.len()).ok() != Some(*length) {
                // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                return Err(PublishError::Directory(format!(
                    "{name} changed length while it was being published"
                )));
            }
            parts.push(input);
        }
        let mut source = SegmentBlob::new(header.clone(), parts);
        let mut buf = [0u8; IO_BUF_BYTES];
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut blob = plain.to_owned();
        let mut created = false;
        if !taken {
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            let key = format!("{}{term_dir}/{blob}", self.base);
            created =
                self.store.create_if_absent(&key, &mut source, &mut buf)? == CreateOutcome::Created;
        }
        if !created {
            // An earlier attempt of this term, or a writer that reused the
            // segment's name, left a blob by it.
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            blob = format!("{segment}-{}.seg", self.ids.next(now_millis));
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            let key = format!("{}{term_dir}/{blob}", self.base);
            oss_blob::ChunkSource::rewind(&mut source)?;
            if self.store.create_if_absent(&key, &mut source, &mut buf)? != CreateOutcome::Created {
                return Err(PublishError::Unusable("a fresh blob name was taken"));
            }
        }
        let mut offset = u64::try_from(header.len()).unwrap_or(u64::MAX);
        for (name, length) in group.iter() {
            let known = Known {
                location: FileLocation::Packed {
                    term_dir,
                    blob: &blob,
                    offset,
                    length: *length,
                }
                .encode(),
                length: *length,
            };
            offset = offset.saturating_add(*length);
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            uploaded.insert((*name).to_owned(), known.clone());
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            entries.insert((*name).to_owned(), known);
        }
        blobs.push(blob);
        Ok(())
    }
}

impl ShardPublisher {
    /// Records where a segment's files lie in a blob that is never uploaded:
    /// the layout [`Self::put_segment`] writes (header, then the files in
    /// blob order), under a name no earlier attempt can have used, since an
    /// extent on a holder is keyed by it.
    #[allow(clippy::too_many_arguments)]
    fn place_segment(
        &mut self,
        dir: &dyn Directory,
        term_dir: &str,
        segment: &str,
        group: &mut [(&str, u64)],
        now_millis: u64,
        uploaded: &mut BTreeMap<String, Known>,
        entries: &mut BTreeMap<String, Known>,
    ) -> Result<(), PublishError> {
        segment_blob_order(group);
        let header = encode_segment_header(group)?;
        for (name, length) in group.iter() {
            if dir.file_length(name).ok() != Some(*length) {
                // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                return Err(PublishError::Directory(format!(
                    "{name} changed length while it was being published"
                )));
            }
        }
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let blob = format!("{segment}-{}.seg", self.ids.next(now_millis));
        let mut offset = u64::try_from(header.len()).unwrap_or(u64::MAX);
        for (name, length) in group.iter() {
            let location = FileLocation::OnDisks {
                term_dir,
                blob: &blob,
                offset,
                length: *length,
            }
            .encode();
            offset = offset.saturating_add(*length);
            let known = Known {
                location,
                length: *length,
            };
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            uploaded.insert((*name).to_owned(), known.clone());
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            entries.insert((*name).to_owned(), known);
        }
        Ok(())
    }

    /// Uploads what `known` does not hold, returning every file of the
    /// commit with its location.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload(
        &mut self,
        dir: &dyn Directory,
        files: &[String],
        term: u64,
        known: &BTreeMap<String, Known>,
        uploaded: &mut BTreeMap<String, Known>,
        blobs: &mut Vec<String>,
        packed_at: &mut Option<BootInstant>,
        now_millis: u64,
    ) -> Result<BTreeMap<String, Known>, PublishError> {
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let term_dir = format!("t={term}");
        // A shard whose gate keeps the node's own copy (an `ebs` index) makes
        // no object-store request for segment bytes: the manifest records
        // where they would lie, and the gate confirms holders have them.
        let on_disks = self.gate_keeps_own();
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut entries: BTreeMap<String, Known> = BTreeMap::new();
        // Fresh files by segment; the commit points ride in the last
        // segment's blob.
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut by_segment: BTreeMap<&str, Vec<(&str, u64)>> = BTreeMap::new();
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut commit_points: Vec<(&str, u64)> = Vec::new();
        for name in files {
            if let Some(have) = known.get(name) {
                entries.insert(name.clone(), have.clone());
                continue;
            }
            let length = dir
                .file_length(name)
                // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
                .map_err(|e| PublishError::Directory(format!("{name}: {e}")))?;
            if length == 0 {
                self.put_whole(&term_dir, name, on_disks, uploaded, &mut entries)?;
                continue;
            }
            if name.starts_with("segments") {
                commit_points.push((name, length));
            } else {
                by_segment
                    .entry(segment_name(name))
                    .or_default()
                    .push((name, length));
            }
        }
        // No fresh segment to carry the commit points: they get a blob of
        // their own, or the manifest would name no commit a reader can open.
        if by_segment.is_empty() && !commit_points.is_empty() {
            by_segment.insert("segments", std::mem::take(&mut commit_points));
        }
        // Segments that already have files published: their next files,
        // such as deletions, cannot take the segment's plain name.
        let published_segments: BTreeSet<&str> = known
            .keys()
            .filter(|n| !n.starts_with("segments"))
            .map(|n| segment_name(n))
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            .collect();
        let last = by_segment.keys().next_back().copied();
        // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
        let mut packable: Vec<(Packable, Part)> = Vec::new();
        for (segment, mut group) in by_segment {
            if Some(segment) == last {
                group.extend(commit_points.iter().copied());
            }
            // ALLOC: a publish's files, names and keys: at most manifest::MAX_FILES entries.
            let plain = format!("{segment}.seg");
            let taken = published_segments.contains(segment);
            if on_disks {
                self.place_segment(
                    dir,
                    &term_dir,
                    segment,
                    &mut group,
                    now_millis,
                    uploaded,
                    &mut entries,
                )?;
                continue;
            }
            if let Some(found) =
                self.pack_candidate(dir, segment, &plain, taken, &mut group, now_millis)?
            {
                packable.push(found);
                continue;
            }
            self.put_segment(
                dir,
                &term_dir,
                segment,
                &plain,
                taken,
                &mut group,
                now_millis,
                uploaded,
                &mut entries,
                blobs,
            )?;
        }
        self.put_packed(packable, packed_at, uploaded, &mut entries)?;
        Ok(entries)
    }
}
