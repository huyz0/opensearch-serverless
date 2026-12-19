//! The branch command line runs outside a node, with no register home of
//! its own: it reads its source's leases in the source's bucket.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::branch::live::LiveStore;
use oss_blob::state::StateStore;

use crate::meta_registers::MetaRegisters;

/// The source's leases in its bucket.
pub(super) fn bucket_leases(store: &LiveStore) -> Arc<dyn StateStore> {
    // ALLOC: one handle, once a command.
    let shared: Arc<dyn BlobStore> = Arc::new(store.clone());
    MetaRegisters::default().lease_state(&shared)
}
