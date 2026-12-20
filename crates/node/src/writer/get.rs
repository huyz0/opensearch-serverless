//! The role's reads of a shard it holds: a document by id, and the index a
//! name resolves to.

use oss_writer::bulk::{IndexInfo, Owner};
use oss_writer::index::Fetched;

use super::{OpenRefused, WriterRole, lock};

impl WriterRole {
    /// The live document of `id`, from this node when it holds the shard and
    /// otherwise from the node that owns it.
    ///
    /// # Errors
    ///
    /// As [`WriterRole::get`], or the owner not answering.
    pub fn get_owned(
        &self,
        index: &IndexInfo,
        shard: u32,
        id: &str,
        realtime: bool,
    ) -> Result<Option<Fetched>, String> {
        match self.owner(index, shard) {
            Owner::Local => self.get(index, shard, id, realtime),
            Owner::Node(node) => self
                .routes
                .get_remote_as(&node, index, shard, id, realtime)
                // ALLOC: error path; one message.
                .map_err(|e| format!("[{}][{shard}] is held by [{node}]: {e}", index.name)),
        }
    }

    /// The index called `name`, as the role's routes know it.
    pub fn index_info(&self, name: &str) -> Option<IndexInfo> {
        self.routes.index(name)
    }

    /// The index a document API naming `name` acts on for `purpose`; see
    /// [`Routes::resolve`](super::Routes::resolve).
    ///
    /// # Errors
    ///
    /// Core's refusal of an alias with no member for `purpose`; a
    /// `store_unavailable_exception` when the store did not answer the lookup.
    pub fn resolve_index(
        &self,
        name: &str,
        purpose: oss_writer::bulk::Purpose,
    ) -> Result<Option<IndexInfo>, oss_rest::Exception> {
        self.routes.resolve(name, purpose)
    }

    /// The live document of `id` in a shard this node owns, opened first
    /// when it is not; see [`oss_writer::index::Shard::get`].
    ///
    /// # Errors
    ///
    /// The shard not opening, released, or the engine failing.
    pub fn get(
        &self,
        index: &IndexInfo,
        shard: u32,
        id: &str,
        realtime: bool,
    ) -> Result<Option<Fetched>, String> {
        if !self.lease_standing() {
            return Err(
                "this node's lease has run out; it holds no shard until it renews".to_owned(),
            );
        }
        let Some(slot) = self.slot(&index.uuid, shard) else {
            return self.get_unopened(index, shard, id, realtime);
        };
        let mut slot = lock(&slot);
        // A failed pipeline is on its way to release (a revoked lease, a
        // failed write): its engine may be behind the log.
        if slot.released() || slot.pipeline().failed() {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{shard}] was released after a failed write",
                index.name
            ));
        }
        slot.get(id, realtime)
    }

    /// The live document of `id` in a shard this node has no slot for. A
    /// shard it handed on or learned another node holds is asked of that
    /// node, as a write is sent there. Otherwise the shard is opened, or
    /// woken from hibernation, as a write opens it: the open replays the log
    /// tail a read must see. A live node holding it is learned and asked, so
    /// the next read goes there without reading the head again.
    fn get_unopened(
        &self,
        index: &IndexInfo,
        shard: u32,
        id: &str,
        realtime: bool,
    ) -> Result<Option<Fetched>, String> {
        let elsewhere = self
            .handed_to(index, shard)
            .or_else(|| self.redirect(&index.uuid, shard));
        let holder = match elsewhere {
            Some(holder) => holder,
            None => match self.slot_or_open(index, shard) {
                Ok(opened) => return lock(&opened).get(id, realtime),
                Err(OpenRefused {
                    holder: Some(holder),
                    ..
                }) => {
                    self.learn_holder(index, shard, &holder);
                    holder
                }
                Err(refused) => return Err(refused.reason),
            },
        };
        let found = self
            .routes
            .get_remote_as(&holder, index, shard, id, realtime);
        if found.is_err() {
            lock(&self.redirects).remove(&(index.uuid.clone(), shard));
        }
        found
    }
}
