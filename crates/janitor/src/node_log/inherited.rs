//! Whether nothing in fenced S3 write-log epochs is still needed, judged
//! without the index descriptors (docs/specs/stock-log-upkeep): the epochs
//! an earlier process of a live node left, or a departed node's.
//!
//! They may go once every shard they hold records of is published past
//! them, or its index was deleted. On a node whose descriptors are a
//! projection that can lag or leave an index out, a missing descriptor
//! proves nothing, so the deleted answer comes from the caller, which must
//! say yes only on positive proof.

use oss_cluster::heads::ShardHeadStore;
use oss_format::ShardHead;

use super::{Commits, Committed, FencedLog};
use crate::JanitorError;

/// Whether every shard `log` names is published past what it holds of it.
/// `log` is the epochs judged, fenced; `deleted` answers whether an index
/// incarnation was deleted, only on proof; `held_by` says whether a head is
/// still held by a process whose records the log holds (an earlier process
/// of a live node, or any process of a departed one). A shard is published
/// when its commit's local checkpoint reaches the log's highest sequence
/// number for it, or its index was deleted; a head `held_by` matches waits
/// for the takeover that replays it.
///
/// # Errors
///
/// [`JanitorError`] for a failed read.
pub fn settled_by_proof(
    log: &dyn FencedLog,
    heads: &ShardHeadStore,
    commits: &dyn Commits,
    deleted: &dyn Fn(&str) -> bool,
    held_by: &dyn Fn(&ShardHead) -> bool,
) -> Result<bool, JanitorError> {
    for shard in log.named()? {
        let held = log.max_seq_no_of(&shard)?;
        if held < 0 {
            continue;
        }
        let Some(name) = shard.index_name.as_deref() else {
            return Ok(false);
        };
        let committed = commits.committed(name, &shard.index_uuid, None, shard.shard)?;
        if matches!(committed, Committed::Commit(Some(checkpoint)) if checkpoint >= held) {
            continue;
        }
        if heads.read(name, shard.shard)?.is_some_and(|h| held_by(&h)) {
            return Ok(false);
        }
        if !deleted(&shard.index_uuid) {
            return Ok(false);
        }
    }
    Ok(true)
}
