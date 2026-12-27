//! A live node's S3 write-log epochs that an earlier process of the same
//! node left: whether nothing in them is still needed, judged without the
//! index descriptors (docs/specs/stock-log-upkeep).
//!
//! A node that restarts under its id names those epochs in its lease ahead
//! of its own, and nothing else ever drops them. They may go once every
//! shard they hold records of is published past them, or its index was
//! deleted. On a node whose descriptors are a projection that can lag or
//! leave an index out, a missing descriptor proves nothing, so the deleted
//! answer comes from the caller, which must say yes only on positive proof.

use oss_cluster::heads::ShardHeadStore;
use oss_format::ShardHead;

use super::{Commits, Committed, FencedLog};
use crate::JanitorError;

/// Whether every shard `log` names is published past what it holds of it.
/// `log` is the inherited epochs of node `node`, fenced; `ephemeral` is the
/// node's running process; `deleted` answers whether an index incarnation
/// was deleted, only on proof. A shard is published when its commit's local
/// checkpoint reaches the log's highest sequence number for it, or its
/// index was deleted; a head an earlier process of the node still holds
/// waits for the takeover that replays it.
///
/// # Errors
///
/// [`JanitorError`] for a failed read.
pub fn inherited_settled(
    log: &dyn FencedLog,
    heads: &ShardHeadStore,
    commits: &dyn Commits,
    deleted: &dyn Fn(&str) -> bool,
    (node, ephemeral): (&str, &str),
) -> Result<bool, JanitorError> {
    let earlier = |head: &ShardHead| {
        head.owner_node_id.as_deref() == Some(node)
            && head.owner_ephemeral_id.as_deref() != Some(ephemeral)
    };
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
        if heads.read(name, shard.shard)?.is_some_and(|h| earlier(&h)) {
            return Ok(false);
        }
        if !deleted(&shard.index_uuid) {
            return Ok(false);
        }
    }
    Ok(true)
}
