//! The cap on the shards not open here that one search may open
//! (`serverless.search.max_cold_shards_per_query`, docs/adr/0109).
//!
//! After pruning, the shards a search queries that are not open on this node
//! are counted. Past the cap the search is refused before any is opened,
//! unless it asks for `allow_partial_activation`: then the open shards and
//! the first cold ones within the cap are searched and the rest answer as
//! failed shards, never opened.

use oss_blob::BlobStore;
use oss_reader::failure::{Failure, SearchError};
use oss_rest::{Request, RestError};
use oss_types::settings::{IntSetting, Scope, Setting};

use super::open_shard::set_key;
use super::plan::PlanReads;
use super::{Answer, SearchService};

/// `serverless.search.max_cold_shards_per_query`: the most shards not open
/// on the node that one search may open. The default is the node's cap on
/// the shards one search visits, so nothing is refused by default. Dynamic.
pub const MAX_COLD_SHARDS: IntSetting = IntSetting::new(
    "serverless.search.max_cold_shards_per_query",
    1_024,
    1,
    i32::MAX,
    Scope::Node,
    "The most shards not open on the node that one search may open, after \
     pruning; past it the search is refused unless it passes \
     allow_partial_activation=true.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[MAX_COLD_SHARDS.setting()];

impl<S: BlobStore + 'static> SearchService<S> {
    /// The most shards not open here one search may open, by the setting:
    /// the cluster register's, else the node's, else 1,024.
    pub fn max_cold_shards(&self) -> usize {
        usize::try_from(self.node_int(&MAX_COLD_SHARDS)).map_or(1, |n| n.max(1))
    }

    /// Holds `members`, the shards a search queries after pruning, in
    /// order, to the cap: refused past it, unless `partial`, when the cold
    /// shards past it are kept in `reads` as not to be searched.
    pub(super) fn cap_cold(
        &self,
        members: &[(&str, u32)],
        partial: bool,
        reads: &mut PlanReads,
    ) -> Result<(), Answer> {
        let budget = self.max_cold_shards();
        if members.len() <= budget {
            return Ok(());
        }
        // ALLOC: one place a cold shard, at most the search's shard cap.
        let cold: Vec<usize> = {
            let open = self.lock();
            members
                .iter()
                .enumerate()
                .filter(|(_, (index, shard))| open.peek(&set_key(index, *shard)).is_none())
                .map(|(at, _)| at)
                .collect()
        };
        if cold.len() <= budget {
            return Ok(());
        }
        if !partial {
            // ALLOC: error path; one message and one box.
            return Err(Answer::Search(Box::new(SearchError::request(
                400,
                Failure::plain(
                    "status_exception",
                    format!(
                        "this search would activate {} shards not open on this node, past the \
                         budget of {budget} ({}). Narrow the indices or the time range, or pass \
                         allow_partial_activation=true to search the first {budget} and have \
                         the rest reported as failed shards",
                        cold.len(),
                        MAX_COLD_SHARDS.key()
                    ),
                ),
            ))));
        }
        for at in cold.into_iter().skip(budget) {
            if let Some((index, shard)) = members.get(at) {
                reads.keep_unsearched(index, *shard, budget);
            }
        }
        Ok(())
    }
}

/// What a cold shard past the cap answers, `budget` being the cap.
pub(super) fn not_searched(budget: usize) -> Box<SearchError> {
    // ALLOC: one message and one box a shard past the cap.
    Box::new(SearchError::request(
        429,
        Failure::plain(
            "status_exception",
            format!(
                "not searched: the query's activation budget of {budget} was spent on other shards"
            ),
        ),
    ))
}

/// `allow_partial_activation`: whether a search past the cap answers from
/// the shards within it.
///
/// # Errors
///
/// A value other than absent, empty, `true` or `false`.
pub(super) fn allow_partial(req: &Request<'_>) -> Result<bool, RestError> {
    super::multi::parse_flag(req.param("allow_partial_activation").as_deref())
}
