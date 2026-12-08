//! What a create tells the rest of the node: a hook called once an index
//! exists, for a feature that attaches something to every new index.

use std::sync::Arc;

use super::IndexService;
use oss_rest::Identity;

use crate::doc_route::scratch::{Caller, Scratch};

/// Called with the memory to reserve from, the index name, its uuid and its creation time
/// in milliseconds, after the index was created. It cannot fail the create:
/// what it could not do it leaves for the feature's own routes.
pub type Created = Arc<dyn Fn(&mut dyn Scratch, &str, &str, i64) + Send + Sync>;

impl IndexService {
    /// Calls `hook` after every create.
    #[must_use]
    pub fn with_created(mut self, hook: Created) -> Self {
        self.created = Some(hook);
        self
    }

    /// Publishes `index.created` to `bus` after every create.
    #[must_use]
    pub fn with_events(mut self, bus: crate::lifecycle_bus::Bus) -> Self {
        self.events = Some(bus);
        self
    }

    pub(super) fn notify_created(&self, caller: &mut Caller<'_>, index: &str, uuid: &str) {
        if let Some(bus) = &self.events {
            bus.publish(
                "index.created",
                caller.identity.map_or("", Identity::name),
                index,
                (self.clock)(),
            );
        }
        if let Some(hook) = &self.created {
            let now = i64::try_from((self.clock)()).unwrap_or(i64::MAX);
            hook(&mut *caller.scratch, index, uuid, now);
        }
    }
}
