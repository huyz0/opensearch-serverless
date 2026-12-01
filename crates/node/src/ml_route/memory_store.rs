//! Where conversational memory lives: documents of two ordinary indexes of the node, written
//! through the path `_bulk` takes and read through its search. The routes talk to this seam, so
//! they are tested over a store of their own and the node's is tested over a real node.

use oss_rest::{Request, RestError};
use serde_json::Value;

/// The node's side of conversational memory.
pub trait MemoryStore: Send + Sync {
    /// Makes sure `index` exists, creating it as `mappings` says (a create's body) when it
    /// does not. Costs a lookup the first time a node asks, and nothing after.
    ///
    /// # Errors
    ///
    /// Why the index could not be looked up or created.
    fn ensure(&self, req: &mut Request<'_>, index: &str, mappings: &Value)
    -> Result<(), RestError>;

    /// Indexes `source` into `index` as `id` (a generated one when none), visible to the next
    /// search. Answers the id.
    ///
    /// # Errors
    ///
    /// Why the write was refused.
    fn put(&self, index: &str, id: Option<&str>, source: &Value) -> Result<String, RestError>;

    /// Deletes `ids` from `index`; an id that is not there is not an error.
    ///
    /// # Errors
    ///
    /// Why the delete was refused.
    fn delete(&self, index: &str, ids: &[String]) -> Result<(), RestError>;

    /// Whether `index` exists.
    ///
    /// # Errors
    ///
    /// Why the lookup failed.
    fn exists(&self, index: &str) -> Result<bool, RestError>;

    /// The search response to `body` over `index`; an index that does not exist yet holds no
    /// hits.
    ///
    /// # Errors
    ///
    /// Why the search was refused or failed.
    fn search(&self, index: &str, body: &Value) -> Result<Value, RestError>;
}
