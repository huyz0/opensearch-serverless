//! The role's reads of a shard it holds: a document by id, and the index a
//! name resolves to.

use oss_writer::bulk::{IndexInfo, Owner};
use oss_writer::index::Fetched;

use super::{WriterRole, lock};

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
    /// Core's refusal of an alias with no member for `purpose`.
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
        let Some(slot) = self.slot(&index.uuid, shard) else {
            // A read of a shard this node owns but has not opened (after a
            // restart) or has hibernated opens or wakes it, as a write does:
            // the open replays the log tail a read must see.
            let opened = self.slot_or_open(index, shard).map_err(|e| e.reason)?;
            return lock(&opened).get(id, realtime);
        };
        let mut slot = lock(&slot);
        if slot.released() {
            // ALLOC: error path; one message.
            return Err(format!(
                "[{}][{shard}] was released after a failed write",
                index.name
            ));
        }
        slot.get(id, realtime)
    }
}
