//! A live node's own logs: whether the shards its earlier epochs name are
//! all published (docs/specs/ebs-quorum-upkeep U3, own node; and the S3
//! epochs its lease inherited, docs/specs/node-inherited-epochs).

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
        self.judge_earlier(node, ephemeral, log, buf, false)
    }

    /// Judges the S3 write-log epochs an earlier process of the live node
    /// `node` left in its lease, fenced as `log`, as [`Self::judge_own`]
    /// does, except that a shard whose commit already holds what `log`
    /// holds of it is published whoever holds its head: only a shard still
    /// needed whose head an earlier process holds is to be taken first, so
    /// an idle published shard costs no take.
    ///
    /// # Errors
    ///
    /// [`JanitorError`] for a failed read.
    pub fn judge_inherited(
        &self,
        node: &str,
        ephemeral: &str,
        log: &dyn FencedLog,
        buf: &mut [u8],
    ) -> Result<OwnJudged, JanitorError> {
        self.judge_earlier(node, ephemeral, log, buf, true)
    }

    fn judge_earlier(
        &self,
        node: &str,
        ephemeral: &str,
        log: &dyn FencedLog,
        buf: &mut [u8],
        commit_first: bool,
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
            let standing = if commit_first {
                self.standing_commit_first(&shard, log, buf, &earlier)?
            } else {
                self.standing(&shard, log, buf, &earlier)?
            };
            match standing {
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
