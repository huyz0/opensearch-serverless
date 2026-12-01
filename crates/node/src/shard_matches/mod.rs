//! The search half of a document walk: which documents of a shard match a
//! query, in sequence-number order, shared by by-query and alerting.

use oss_coordinator::docs::by_query::Hit;
use oss_rest::RestError;

#[cfg(feature = "reader")]
mod search;
#[cfg(feature = "reader")]
pub use search::SearchMatches;

/// The search half of a by-query walk: which documents of a shard match a
/// query, in sequence-number order.
pub trait ShardMatches: Send + Sync {
    /// The newest sequence number matching `query` on `shard` of `index`.
    ///
    /// # Errors
    ///
    /// The search's refusal.
    fn newest(&self, index: &str, shard: u32, query: &str) -> Result<Option<i64>, RestError>;

    /// At most `size` matches of `query` on `shard` of `index` with a
    /// sequence number up to `up_to`, after `after` when given, ascending.
    ///
    /// # Errors
    ///
    /// The search's refusal.
    fn page(
        &self,
        index: &str,
        shard: u32,
        query: &str,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError>;
}
