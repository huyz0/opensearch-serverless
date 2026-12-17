//! Winning the head of an `ebs` shard (docs/specs/ebs-quorum-takeover
//! sub-slice 3e-ii, docs/specs/ebs-own-reopen).

use oss_cluster::heads::Acquisition;
use oss_writer::bulk::IndexInfo;
use oss_writer::log::OwnReopen;

use super::{HeadOpener, OpenRefused};
use crate::writer::WriterRole;

impl HeadOpener {
    /// Wins the head of shard `shard` of `ebs` index `index`: without
    /// naming anyone where it can be; else as any shard is won, the named
    /// writers' quorum logs then replayed. A shard this process logged
    /// entries of unpublished first has the epochs holding them closed
    /// (docs/specs/ebs-own-reopen), so this node is replayed as any named
    /// writer is; while that cannot be done now, the open is refused and a
    /// later write tries again.
    pub(super) fn acquire_ebs(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<Acquisition, OpenRefused> {
        let clean = match role.quorum_log_reopen(index, shard) {
            OwnReopen::Clean => true,
            OwnReopen::Ready => false,
            // ALLOC: error path; one message.
            OwnReopen::Busy => {
                return Err(OpenRefused::from(format!(
                    "[{}][{shard}] {}",
                    index.name,
                    crate::writer::committers::NO_EBS_TAKEOVER
                )));
            }
        };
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
            None => self
                .heads
                .acquire(
                    &index.name,
                    shard,
                    &self.node_id,
                    &self.ephemeral_id,
                    Some(&index.uuid),
                )
                .map_err(|e| OpenRefused::from(e.to_string())),
        }
    }
}
