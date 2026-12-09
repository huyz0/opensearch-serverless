//! A dead node's quorum log: its register's closed epochs forgotten, and
//! its lease's marker cleared, once nothing they hold is unpublished
//! (docs/specs/ebs-quorum-upkeep U3).

use super::{Collected, Collector, QuorumLogs};
use crate::JanitorError;

impl Collector<'_> {
    /// Collects the quorum log of `node`, dead as process `ephemeral`: its
    /// open epochs closed, each shard its closed epochs name judged as an
    /// S3 log's are, then the closed epochs forgotten by one swap on the
    /// register as judged and the lease's marker cleared by a swap a node
    /// that came back wins.
    pub(super) fn collect_quorum(
        &self,
        logs: &dyn QuorumLogs,
        node: &str,
        ephemeral: &str,
        buf: &mut [u8],
    ) -> Result<Collected, JanitorError> {
        let log = logs.fence(node)?;
        for shard in log.named()? {
            if !self.published_past(node, &shard, log.as_ref(), buf)? {
                return Ok(Collected::StillNeeded);
            }
        }
        if self.dry_run {
            return Ok(Collected::WouldCollect);
        }
        // An epoch opened or closed since the judgment makes the swap
        // conflict: judged again on the next try.
        if !log.forget()? {
            return Ok(Collected::StillNeeded);
        }
        if !self.membership.forget_quorum_log(node, ephemeral)? {
            return Ok(Collected::StillNeeded);
        }
        Ok(Collected::Collected)
    }
}
