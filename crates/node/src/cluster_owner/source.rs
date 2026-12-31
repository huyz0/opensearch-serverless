//! Which indexes exist, as the cluster half of the writer's routes asks.

use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, Purpose};

/// Which indexes exist.
pub trait IndexSource: Send + Sync {
    /// The index called `name`, if there is one.
    fn index(&self, name: &str) -> Option<IndexInfo>;

    /// The index called `name` as a cache already holds it, with no
    /// request; none when nothing holds it.
    fn cached(&self, _name: &str) -> Option<IndexInfo> {
        None
    }

    /// As `Routes::resolve` in the writer: an alias's member for `purpose`.
    ///
    /// # Errors
    ///
    /// Core's refusal of an alias with no member for `purpose`; a
    /// `store_unavailable_exception` when the store did not answer the lookup.
    fn resolve(&self, name: &str, _purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        Ok(self.index(name))
    }
}
