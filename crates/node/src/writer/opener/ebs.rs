//! Winning the head of an `ebs` shard (docs/specs/ebs-quorum-takeover
//! sub-slice 3e-ii).

use oss_cluster::heads::Acquisition;
use oss_writer::bulk::IndexInfo;

use super::{HeadOpener, OpenRefused};
use crate::writer::WriterRole;

impl HeadOpener {
    /// Wins the head of shard `shard` of `ebs` index `index`: without
    /// naming anyone where it can be; else, where this process logged
    /// nothing of it unpublished, as any shard is won, the named writers'
    /// quorum logs then replayed. A shard with entries of this process's
    /// own live log is refused (D4: reading that log unsealed is not built).
    pub(super) fn acquire_ebs(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<Acquisition, OpenRefused> {
        let clean = role.quorum_log_clean(index, shard);
        let unnamed = self
            .heads
            .acquire_unnamed(
                &index.name,
                shard,
                (&self.node_id, &self.ephemeral_id),
                Some(&index.uuid),
                clean,
            )
            .map_err(|e| OpenRefused::from(e.to_string()))?;
        match unnamed {
            Some(acquisition) => Ok(acquisition),
            None if clean => self
                .heads
                .acquire(
                    &index.name,
                    shard,
                    &self.node_id,
                    &self.ephemeral_id,
                    Some(&index.uuid),
                )
                .map_err(|e| OpenRefused::from(e.to_string())),
            // ALLOC: error path; one message.
            None => Err(OpenRefused::from(format!(
                "[{}][{shard}] {}",
                index.name,
                crate::writer::committers::NO_EBS_TAKEOVER
            ))),
        }
    }
}
