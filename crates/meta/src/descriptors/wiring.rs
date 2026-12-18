//! What a [`DescriptorStore`] is wired to beyond its registers' keys: the
//! register store, the change stripes and the change listener.

use std::sync::Arc;

use oss_blob::state::StateStore;

use super::{DescriptorStore, Listener};
use crate::changes::ChangeStripes;

impl DescriptorStore {
    /// This store with its registers in `state`, not the object store's,
    /// its change stripes included; every node of a deployment must use the
    /// same. The object store still holds the indices' data.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.stripes = self
            .stripes
            .take()
            .map(|stripes| stripes.with_state(Arc::clone(&state)));
        self.state = state;
        self.registers_elsewhere = true;
        self
    }

    /// The register store this catalog is in: where every other reader of
    /// a deployment's registers (commit manifests, shard heads) must read
    /// them too.
    #[must_use]
    pub fn registers(&self) -> &Arc<dyn StateStore> {
        &self.state
    }

    /// Whether [`Self::registers`] is not the object store's own, so a
    /// purge that lists and deletes a shard's blobs must remove its commit
    /// register there too.
    #[must_use]
    pub fn registers_elsewhere(&self) -> bool {
        self.registers_elsewhere
    }

    /// Records every update and delete of a descriptor in its change
    /// stripe, as the Java's `recordChangesIn`. Every node of a deployment
    /// must record them for any writer to confirm an index by its stripe.
    /// An update then costs a stripe read and swap more, a delete two. The
    /// stripes live in this store's registers, wherever `stripes` was
    /// built, so the two never split.
    #[must_use]
    pub fn record_changes_in(mut self, stripes: ChangeStripes) -> Self {
        self.stripes = Some(stripes.with_state(Arc::clone(&self.state)));
        self
    }

    /// Tells `listener` the name of each record this store creates, updates
    /// or deletes, once the change applied, as the Java's `onChanged`: a
    /// node's routing cache forgets the name, so its next request reads
    /// the change. One listener a store: a later call replaces it, and a
    /// cache only sees the changes of the store wired to it.
    #[must_use]
    pub fn on_changed(mut self, listener: Listener) -> Self {
        self.on_changed = Some(listener);
        self
    }
}
