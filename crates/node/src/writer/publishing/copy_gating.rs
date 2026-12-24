//! How a node's publishes go through copy gates (docs/specs/ebs-copy-confirm,
//! docs/specs/ebs-opt-in): which publish lock a shard takes, how many shards
//! a pass publishes at once, and the gates' installation.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::copy_gate::{CopyGates, ShardGate};

use super::super::gate::Gate;
use super::super::packs::Packs;
use super::{GATED_PASS_THREADS, Key, Publishing, lock};

impl Publishing {
    /// Held across taking `key`'s snapshot and publishing it: with packs on,
    /// or its copy gate on, the shard's own gate, so shards publish together
    /// (sharing a pack, or each waiting on its holders); else the one every
    /// shard shares.
    pub(in crate::writer) fn gate(&self, key: &Key, index: &str) -> Gate<'_> {
        // Noted first, whatever else asks for the shard's own lock.
        let on = self.copies_on(key, index);
        self.gates
            .take(key, on || self.packs.is_some() || self.gated)
    }

    /// Whether `key`'s copy gate is on on a node not made to publish after
    /// copies, noted for [`Self::pass_threads`]. No request.
    fn copies_on(&self, key: &Key, index: &str) -> bool {
        let Some(gates) = self.copy_gates.get() else {
            return false;
        };
        let resolved = gates.resolves_on(index, &key.0);
        let mut noted = lock(&self.on);
        // A cache miss keeps what was last found: a shard whose index
        // enforces is not put under the node-wide lock while its gate,
        // which keeps the mode it learnt, still waits on holders.
        let on = resolved.unwrap_or_else(|| noted.contains(key));
        if on {
            if !noted.contains(key) {
                // ALLOC: one key a shard whose gate is on, once.
                noted.insert(key.clone());
            }
        } else if !noted.is_empty() {
            noted.remove(key);
        }
        on
    }

    /// Whether some shard's copy gate may be on: always on a node made to
    /// publish after copies; else when the cluster's mode is on or some
    /// shard's last publish found its own gate on.
    pub(in crate::writer) fn some_gated(&self) -> bool {
        self.gated
            || self.copy_gates.get().is_some_and(|gates| {
                gates.config().mode != crate::copy_gate::Mode::Off
                    || !lock(&self.on).is_empty()
                    || gates.any_short()
            })
    }

    /// How many shards a pass may publish at once: 1 with packs off, and
    /// at least [`GATED_PASS_THREADS`] while copy gates may be on.
    pub(in crate::writer) fn pass_threads(&self) -> usize {
        let threads = self.packs.as_ref().map_or(1, Packs::threads);
        if self.some_gated() {
            threads.max(GATED_PASS_THREADS)
        } else {
            threads
        }
    }

    /// How many staged shards a checkpoint pass flushes at once: one, as
    /// ever, unless copy gates may be on, when a shard waits on its holders.
    pub(in crate::writer) fn flush_threads(&self) -> usize {
        if self.some_gated() {
            self.pass_threads()
        } else {
            1
        }
    }

    /// Makes this node publish after copies: per-shard publish gates, and
    /// no publish until the node installs the gates
    /// ([`crate::writer::WriterRole::set_copy_gates`]).
    #[must_use]
    pub fn expecting_copy_gates(mut self) -> Self {
        self.gated = true;
        self
    }

    /// Installs the copy gates every publisher asks before a swap. False
    /// when installed already, or when the node was not made to expect them.
    pub(in crate::writer) fn set_copy_gates(
        &self,
        gates: Arc<crate::copy_gate::CopyGates>,
    ) -> bool {
        self.gated && self.copy_gates.set(gates).is_ok()
    }

    /// Installs copy gates on a node not made to expect them: a shard is
    /// gated only while its mode, its index's or the cluster's, is on, and
    /// one that is off publishes as before (docs/specs/ebs-opt-in). False
    /// when installed already, or when the node was made to expect them.
    pub(in crate::writer) fn offer_copy_gates(
        &self,
        gates: Arc<crate::copy_gate::CopyGates>,
    ) -> bool {
        !self.gated && self.copy_gates.set(gates).is_ok()
    }

    /// The copy gates, once installed.
    pub(in crate::writer) fn copy_gates(&self) -> Option<&Arc<crate::copy_gate::CopyGates>> {
        self.copy_gates.get()
    }

    /// Whether a publish of `key` that swaps may start now: false while its
    /// copy gate holds the shard back or the gates are not installed yet,
    /// so a writer takes and restores nothing it could not publish. Makes
    /// no publisher and reads nothing: a shard with none, or one whose
    /// publisher is busy publishing, is judged by a fresh gate (the fleet
    /// alone).
    pub(in crate::writer) fn copies_ready(&self, key: &Key, index: &str) -> bool {
        let Some(gates) = self.copy_gates.get() else {
            return !self.gated;
        };
        let known = lock(&self.publishers).get(key).map(Arc::clone);
        if let Some(publisher) = known
            && let Ok(publisher) = publisher.try_lock()
            && publisher.has_copy_gate()
        {
            return publisher.gate_ready();
        }
        oss_writer::publish::CopyGate::ready(&*self.gate_for(gates, index, key))
    }

    /// Notes that index `uuid` is on node disks, as its descriptor names it
    /// when a shard of it opens: its gates keep the writer's own copy
    /// whatever the index cache says.
    pub(in crate::writer) fn note_on_disks(&self, uuid: &str) {
        let mut on = lock(&self.on_disks);
        if !on.contains(uuid) {
            // ALLOC: one uuid an index on node disks opened here.
            on.insert(uuid.to_owned());
        }
    }

    /// The gate of shard `key` of `index`, told when its index opened on
    /// node disks.
    pub(in crate::writer) fn gate_for(
        &self,
        gates: &Arc<CopyGates>,
        index: &str,
        key: &Key,
    ) -> Arc<ShardGate> {
        let gate = gates.for_shard(index, &key.0, key.1);
        if lock(&self.on_disks).contains(&key.0) {
            gate.opened_on_disks();
        }
        gate
    }
}

/// Index uuids opened on node disks.
pub(in crate::writer) type OnDisks = Mutex<HashSet<String>>;

impl super::super::WriterRole {
    /// Notes that index `uuid` is on node disks (`Publishing::note_on_disks`).
    pub(in crate::writer) fn note_on_disks(&self, uuid: &str) {
        if let Some(publishing) = &self.publishing {
            publishing.note_on_disks(uuid);
        }
    }
}

impl crate::writer::WriterRole {
    /// Installs the copy gates this role's publishers ask before each swap
    /// (docs/specs/ebs-copy-confirm); false when the role does not publish
    /// or has gates already.
    /// Each index's own copy count, spare count and gate mode are read from the index
    /// cache writes keep, with no request; another uuid is a miss
    /// (docs/specs/ebs-settings AC-9, docs/specs/ebs-opt-in).
    pub fn set_copy_gates(&self, gates: Arc<crate::copy_gate::CopyGates>) -> bool {
        let routes = Arc::clone(&self.routes);
        gates.set_index_copies(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a rule read: a few a
            // publish round and one a gated write.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.min_copies).flatten()
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_spares(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a commit's round.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.spare).flatten()
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_modes(Box::new(move |name, uuid| {
            use crate::copy_gate::Mode;
            use oss_writer::bulk::IndexGate;
            // ALLOC: one cached index entry cloned a mode read, as above.
            let index = routes.cached(name)?;
            let gate = (index.uuid == uuid).then_some(index.copy_gate)?;
            Some(gate.map(|g| match g {
                IndexGate::Off => Mode::Off,
                IndexGate::Observe => Mode::Observe,
                IndexGate::Enforce => Mode::Enforce,
            }))
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_on_disks(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a read, as above.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.caps.local_copies)
        }));
        self.publishing
            .as_ref()
            .is_some_and(|p| p.set_copy_gates(Arc::clone(&gates)) || p.offer_copy_gates(gates))
    }

    /// Shard `shard` of index `index` as a peer copy reads it, from the
    /// index cache and placement with no request: the index's own copy
    /// count and the shard's writer; `None` when the index is not cached.
    pub fn shard_copies(
        &self,
        index: &str,
        shard: u32,
    ) -> Option<(Option<usize>, oss_writer::bulk::Owner)> {
        // ALLOC: one cached index entry cloned a peer copy batch.
        let info = self.routes.cached(index)?;
        let owner = self.routes.owner(&info, shard);
        Some((info.min_copies, owner))
    }

    /// The copy gates this role's publishers ask, once installed.
    #[must_use]
    pub fn copy_gates(&self) -> Option<Arc<crate::copy_gate::CopyGates>> {
        self.publishing
            .as_ref()
            .and_then(|p| p.copy_gates())
            .map(Arc::clone)
    }

    /// [`Self::copy_gates`] while some shard's publishes may go through
    /// them: what node stats show (a writer whose every shard is off shows
    /// no section, as before docs/specs/ebs-opt-in).
    #[must_use]
    pub fn gating_copy_gates(&self) -> Option<Arc<crate::copy_gate::CopyGates>> {
        let publishing = self.publishing.as_ref()?;
        publishing
            .some_gated()
            .then(|| publishing.copy_gates().map(Arc::clone))
            .flatten()
    }

    /// The checkpoint age this role stages commits for, when it publishes
    /// and stages.
    #[must_use]
    pub fn checkpoint_age(&self) -> Option<super::CheckpointAge> {
        self.publishing
            .as_ref()
            .and_then(Publishing::checkpoint_age)
    }
}
