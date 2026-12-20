//! A live node's own quorum log: whether the shards its earlier epochs
//! name are all published (docs/specs/ebs-quorum-upkeep U3, own node).

use oss_format::{ShardHead, ShardKey};

use super::{Collector, FencedLog, Standing};
use crate::JanitorError;

/// What judging a live node's own fenced quorum log found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnJudged {
    /// Every shard named is published: the log's closed epochs may go.
    pub published: bool,
    /// Shards whose head an earlier process of the node still holds: taken
    /// by this process first (replaying them), then judged again.
    pub take: Vec<ShardKey>,
}

impl Collector<'_> {
    /// Judges every shard `log`, the fenced quorum log of the live node
    /// `node` running as process `ephemeral`, names, as a dead node's are:
    /// a head held by this process, by another node or by none is judged
    /// by its commit; a head an earlier process of `node` holds is to be
    /// taken first. Reads one descriptor and head a shard, and its commit
    /// unless an earlier process holds the head.
    ///
    /// # Errors
    ///
    /// [`JanitorError`] for a failed read.
    pub fn judge_own(
        &self,
        node: &str,
        ephemeral: &str,
        log: &dyn FencedLog,
        buf: &mut [u8],
    ) -> Result<OwnJudged, JanitorError> {
        let earlier = |head: &ShardHead| {
            head.owner_node_id.as_deref() == Some(node)
                && head.owner_ephemeral_id.as_deref() != Some(ephemeral)
        };
        let mut judged = OwnJudged {
            published: true,
            take: Vec::new(),
        };
        for shard in log.named()? {
            match self.standing(&shard, log, buf, &earlier)? {
                Standing::Published => {}
                Standing::Needed => judged.published = false,
                Standing::HeadHeld => {
                    judged.published = false;
                    // ALLOC: one key a shard an earlier process holds, at most the shards named.
                    judged.take.push(shard);
                }
            }
        }
        Ok(judged)
    }
}
