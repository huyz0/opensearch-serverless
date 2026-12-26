//! A stock member's statistics of one copy, as the Java's index stats ask
//! them: only what the member can count, from the commit it already holds,
//! with no request.
//!
//! `docs` is the commit's live documents and the bytes of its segments: the
//! writer's newest commit for a primary held here, the commit last read for
//! a replica; absent before the copy has a commit here. `store` is what this
//! node keeps on its disk for the copy, which is nothing (the files are in
//! the bucket, and the page cache is the node's, not the copy's), with
//! `reserved_size` unknown. Every other section is absent.

use oss_meta::CommitSegments;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats, Flag, StoreStats};

/// What a commit counts: its live documents and its segments' bytes, each
/// none when the manifest does not record it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Counted {
    pub(crate) docs: Option<u64>,
    pub(crate) bytes: Option<u64>,
}

impl Counted {
    /// What the commit `manifest` counts; none when it does not parse.
    pub(crate) fn of_manifest(manifest: &[u8]) -> Option<Self> {
        let commit = CommitSegments::of_manifest(manifest).ok()?;
        // As the Java sums `SegmentCommitInfo.sizeInBytes`: the segments'
        // files, not `segments_N`.
        let bytes = commit
            .segments
            .iter()
            .try_fold(0u64, |sum, s| sum.checked_add(s.bytes?));
        Some(Self {
            docs: commit.docs,
            bytes,
        })
    }
}

/// What a copy counts for `flags`, by the commit `counted` describes.
pub(super) fn of_commit(counted: Option<Counted>, flags: &CommonStatsFlags) -> CommonStats {
    let mut stats = CommonStats::default();
    if flags.has(Flag::Docs) {
        stats.docs = counted.and_then(|commit| {
            Some(DocsStats {
                count: i64::try_from(commit.docs?).ok()?,
                // The manifest records no deleted count; the wire has no
                // way to leave it out alone (a gap of the spec).
                deleted: 0,
                // Unrecorded lengths count 0, the one value the wire's
                // vlong can carry for unknown (a gap of the spec).
                total_size_in_bytes: commit
                    .bytes
                    .and_then(|b| i64::try_from(b).ok())
                    .unwrap_or(0),
            })
        });
    }
    if flags.has(Flag::Store) {
        stats.store = Some(StoreStats {
            size_in_bytes: 0,
            reserved_size: -1,
        });
    }
    stats
}
