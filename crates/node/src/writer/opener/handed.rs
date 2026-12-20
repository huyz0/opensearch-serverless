//! A hand-over of a shard on node disks (docs/specs/ebs-accept, EA-iii
//! design D4): the standby's commit is kept from the nodes holding it, the
//! old holder first, into this node's local copies before the head moves,
//! and restored from them alone; the open after the hand-over keeps what
//! was published since the same way and reads the rest from the same local
//! copies, never the object store.

use oss_format::{CommitManifest, ShardRef};
use oss_mem::MemoryBudget;
use oss_writer::takeover::Reads;

use super::HeadOpener;
use crate::writer::WriterRole;
use crate::writer::prepare::standby::{Standby, read_register, restore_standby, standby_from};

impl HeadOpener {
    /// [`super::ShardOpener::standby`]: the commit read from the catalog's
    /// register store and restored from the object store.
    pub(super) fn standby_restored(
        &self,
        at: &ShardRef<'_>,
        budget: (&MemoryBudget, u64),
    ) -> Result<Option<Standby>, String> {
        let registers = self.descriptors.shard_registers().as_ref();
        let store = self.store.as_ref();
        restore_standby(registers, store, &self.base, at, self.buffer_bytes, budget)
    }

    /// [`super::ShardOpener::standby_on_disks`]: the register read from the
    /// catalog's register store, its commit kept from holders with
    /// `from` first in the bulk class, then the standby restored from this
    /// node's local copies, one read a run of touching files. No standby,
    /// and nothing kept, when the gates, their keeper or the local copies
    /// are not ready, with no commit, or for a commit past the standby's
    /// bound or with a file of unknown length; none either when the keep is
    /// refused. The open after the hand-over keeps the commit then.
    pub(super) fn standby_kept(
        &self,
        role: &WriterRole,
        at: &ShardRef<'_>,
        budget: (&MemoryBudget, u64),
        from: Option<&str>,
    ) -> Result<Option<Standby>, String> {
        let Some(gates) = role.copy_gates().filter(|g| g.can_keep_taken()) else {
            return Ok(None);
        };
        let Some(local) = gates.on_disks_store() else {
            return Ok(None);
        };
        let registers = self.descriptors.shard_registers().as_ref();
        let Some(register) = read_register(registers, &self.base, at, self.buffer_bytes) else {
            return Ok(None);
        };
        // A commit past the standby's bound keeps no standby: nothing is
        // copied for it before the hand-over.
        if !within(&register.0, &self.base, at, budget.1) {
            return Ok(None);
        }
        // The seed is the hand-over open's to plant, from its own keep.
        if gates
            .keep_standby(at, (&register.0, register.1), from)
            .is_err()
        {
            return Ok(None);
        }
        standby_from(
            local.as_ref(),
            &self.base,
            at,
            register,
            (self.buffer_bytes, Reads::Runs),
            budget,
        )
    }
}

/// Whether the commit `manifest` names resolves with every file's length
/// known and at most `max_bytes` in all.
fn within(manifest: &[u8], base: &str, at: &ShardRef<'_>, max_bytes: u64) -> bool {
    let Ok(parsed) = CommitManifest::parse(manifest) else {
        return false;
    };
    let Ok(files) = at.resolve(base, &parsed) else {
        return false;
    };
    let mut total = 0u64;
    for file in files {
        let Some(length) = file.length else {
            return false;
        };
        total = total.saturating_add(length);
    }
    total <= max_bytes
}
