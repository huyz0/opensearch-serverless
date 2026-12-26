//! A stock member's statistics of one copy, as the Java's index stats ask
//! them: only what the member can count honestly, from the commit it
//! already holds, with no request.
//!
//! `docs` is the commit's live documents and their bytes: the writer's
//! newest commit for a primary held here, the commit last read for a
//! replica; absent before the copy has a commit here. `store` is what this
//! node keeps on its disk for the copy, which is nothing (the files are in
//! the bucket, and the page cache is the node's, not the copy's), with
//! `reserved_size` unknown. Every other section is absent.

use oss_meta::CommitSegments;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, DocsStats, Flag, StoreStats};

/// What a copy counts for `flags`, by the commit `summary` holds.
pub(super) fn of_commit(summary: Option<&CommitSegments>, flags: &CommonStatsFlags) -> CommonStats {
    let mut stats = CommonStats::default();
    if flags.has(Flag::Docs) {
        stats.docs = summary.and_then(|commit| {
            Some(DocsStats {
                count: i64::try_from(commit.docs?).ok()?,
                // A commit records its live documents only.
                deleted: 0,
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
