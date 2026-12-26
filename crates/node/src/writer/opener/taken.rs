//! Opening a taken shard of an index on node disks (docs/specs/ebs-accept,
//! EA-iii design): the commit its register names is kept from holders
//! first, then restored from this node's own local copies, never read from
//! the object store.

use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_format::ShardRef;
use oss_writer::bulk::IndexInfo;
use oss_writer::takeover::{Reads, restore_value_as};

use super::{HeadOpener, OpenRefused};
use crate::copy_gate::TakenSeed;
use crate::writer::WriterRole;

/// The store a commit is restored from and what to remember once it opens.
type Kept = (Option<Arc<dyn BlobStore>>, Option<TakenSeed>);

impl HeadOpener {
    /// Refuses, before any head is taken, a take of a shard on node disks
    /// this node cannot keep: no copy gates, keeper or local copies yet (a
    /// node keeping no local copies never takes one), unless the role was
    /// told to take such shards with no copy gates
    /// ([`WriterRole::take_on_disks_ungated`]).
    pub(super) fn taken_ready(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), OpenRefused> {
        let ready = match role.copy_gates() {
            Some(gates) => gates.can_keep_taken(),
            None => role.takes_on_disks_ungated(),
        };
        if ready {
            return Ok(());
        }
        Err(OpenRefused::from(format!(
            // ALLOC: error path; one message.
            "[{}][{shard}] is kept on node disks and this node cannot keep it: its local copies \
             and their keeper are not ready (a node keeping no local copies never takes one)",
            index.name
        )))
    }

    /// Keeps the commit `register` names (its bytes and version) for shard
    /// `at` from holders, the previous owner `taken` first, before the
    /// shard opens here under `term`, the head's; a shard woken here
    /// (`woke`) has its sets kept already, and nothing is kept with no
    /// commit. Returns the store over this node's local copies the commit
    /// is restored from, and the seed its gate takes once the shard opens.
    pub(super) fn keep_taken(
        &self,
        role: &WriterRole,
        at: &ShardRef<'_>,
        register: Option<&(Vec<u8>, u64)>,
        (term, woke, taken): (i64, bool, Option<&str>),
    ) -> Result<Kept, OpenRefused> {
        let Some((value, generation)) = register else {
            return Ok((None, None));
        };
        let refused = |why: String| {
            OpenRefused::from(format!(
                // ALLOC: error path; one message.
                "[{}][{}] cannot keep its commit from the nodes holding it: {why}",
                at.index, at.shard
            ))
        };
        let gates = role
            .copy_gates()
            .ok_or_else(|| refused("its copy gates are not installed yet".to_owned()))?;
        let local = gates
            .on_disks_store()
            .ok_or_else(|| refused("this node's local copies are not ready".to_owned()))?;
        if woke {
            return Ok((Some(local), None));
        }
        // Kept at the key the take's claim uses, which refuses a term below
        // zero the same way.
        let term = u64::try_from(term).map_err(|_| refused(format!("its head's term {term}")))?;
        let seed = gates
            .keep_taken(at, (value, *generation), (term, taken))
            // ALLOC: error path; one message.
            .map_err(|why| refused(format!("{why:?}")))?;
        Ok((Some(local), Some(seed)))
    }

    /// Hands shard `at`'s gate the set its successor kept, once the shard
    /// opened: its first publish sends only what it adds.
    pub(super) fn seed_taken(&self, role: &WriterRole, at: &ShardRef<'_>, seed: Option<TakenSeed>) {
        if let (Some(gates), Some(seed)) = (role.copy_gates(), seed) {
            gates.seed_taken(at, seed);
        }
    }

    /// Restores into `dir` the commit `register` names for shard `at` from
    /// `local`, this node's local copies alone, one read a run of touching
    /// files; nothing with no commit.
    pub(super) fn restore_local(
        &self,
        dir: &ByteBuffersDirectory,
        at: &ShardRef<'_>,
        register: Option<&(Vec<u8>, u64)>,
        local: Option<&dyn BlobStore>,
    ) -> Result<(), String> {
        let Some((value, generation)) = register else {
            return Ok(());
        };
        let local = local.ok_or("this node's local copies are not ready")?;
        // ALLOC: one buffer a restore, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        restore_value_as(
            local,
            &self.base,
            at,
            (value, *generation),
            dir,
            &mut buf,
            Reads::Runs,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
}
