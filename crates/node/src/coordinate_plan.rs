//! Which shards a search visits: the routing narrowing and the sharded answer.

use std::time::Instant;

use oss_blob::BlobStore;
use oss_reader::dsl::SearchSource;
use oss_rest::{Response, RestError};

use super::super::uri_query::route::{Asked, Route, narrow};
use super::{Answer, SearchService, Visit};

impl<S: BlobStore + 'static> SearchService<S> {
    /// What a search of `index` visits: its shard count, and the shards
    /// `routing` narrows it to on an index of several. A routing partition
    /// or a shard mode visits every shard. The count comes from an open
    /// shard 0, else from the descriptor, one GET kept in `reads` for the
    /// opens; an index of one shard is opened now, on that read, since the
    /// search runs on it next.
    pub(in super::super) fn shard_plan(
        &self,
        index: &str,
        route: Route<'_>,
        reads: &mut super::super::plan::PlanReads,
    ) -> Result<(usize, Option<Vec<u32>>), Answer> {
        let planned = self.plan_indexes(&[index], reads)?;
        let Some(shape) = planned.first().map(|p| &p.shape) else {
            return Ok((0, None));
        };
        let (count, only) = routed(shape, route);
        if count == 1 && only.is_none() {
            self.open_shard_ahead(index, 0, false, reads.ahead(index, 0))?;
        }
        Ok((only.as_ref().map_or(count, Vec::len), only))
    }

    /// [`Self::shard_plan`] of the route `req`'s `routing` and `preference`
    /// ask for.
    pub(in super::super) fn asked_plan(
        &self,
        index: &str,
        req: &oss_rest::Request<'_>,
        reads: &mut super::super::plan::PlanReads,
    ) -> Result<(usize, Option<Vec<u32>>), Answer> {
        let asked = Asked::of(req).map_err(Answer::Rest)?;
        self.shard_plan(index, asked.route(), reads)
    }

    /// Answers `source` over the shards `plan` (from [`Self::shard_plan`])
    /// visits, less those its query rules out, refusing a collapse over them
    /// and a search past the cold-shard cap unless `partial`.
    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn handle_planned(
        &self,
        resp: &mut Response<'_>,
        index: &str,
        plan: &(usize, Option<Vec<u32>>),
        reads: &mut super::super::plan::PlanReads,
        source: &SearchSource,
        partial: bool,
        started: Instant,
    ) -> Result<(), RestError> {
        if source.collapse.is_some() {
            return Err(RestError::illegal_argument(
                "[collapse] over an index of several shards is not supported by this node yet",
            ));
        }
        let shards: Vec<u32> = match &plan.1 {
            Some(only) => only.clone(),
            // ALLOC: one number a shard of the index, at most the search's shard cap.
            None => (0..plan.0).filter_map(|n| u32::try_from(n).ok()).collect(),
        };
        // ALLOC: one pair a shard visited.
        let members: Vec<(&str, u32)> = shards.iter().map(|n| (index, *n)).collect();
        let skip = self.pruned(&members, source, reads);
        // ALLOC: one number a shard searched.
        let kept: Vec<u32> = shards
            .iter()
            .zip(&skip)
            .filter(|(_, skipped)| !**skipped)
            .map(|(n, _)| *n)
            .collect();
        let skipped = shards.len().saturating_sub(kept.len());
        // ALLOC: one pair a shard searched.
        let queried: Vec<(&str, u32)> = kept.iter().map(|n| (index, *n)).collect();
        if let Err(e) = self.cap_cold(&queried, partial, reads) {
            return match e {
                Answer::Rest(e) => Err(e),
                Answer::Search(e) => super::super::send(resp, &e),
            };
        }
        let visit = Visit {
            shards: kept.len(),
            only: Some(&kept),
            members: None,
            stop: None,
            reads: Some(reads),
            skipped,
        };
        self.handle_sharded(resp, index, visit, source, started)
    }
}

/// The shard count of an index of `shape`, and the shards `route` narrows a
/// search of it to: its routing values on an index of several, then the
/// shards its preference names.
pub(in super::super) fn routed(
    shape: &super::super::plan::Shape,
    route: Route<'_>,
) -> (usize, Option<Vec<u32>>) {
    narrow(by_routing(shape, route.routing), route.shards)
}

/// The shard count of an index of `shape`, and the shards `routing`
/// narrows a search of it to when it has several. A shard mode visits its
/// live units, or each routing value's own.
fn by_routing(
    shape: &super::super::plan::Shape,
    routing: Option<&str>,
) -> (usize, Option<Vec<u32>>) {
    let shards = shape.shards;
    let count = usize::try_from(shards).unwrap_or(usize::MAX);
    let values = oss_cluster::routing::search_routings(routing);
    if let Some(layout) = shape.layout.clone() {
        let routing = oss_cluster::routing::IndexRouting::Units(layout);
        // ALLOC: one number per live unit visited.
        let only: Vec<u32> = if values.is_empty() {
            routing.live_shards()
        } else {
            routing
                .shards_for_search(&values)
                .map_or_else(|| routing.live_shards(), |set| set.into_iter().collect())
        };
        return (only.len(), Some(only));
    }
    if shards < 2 || values.is_empty() {
        return (count, None);
    }
    let layout = oss_cluster::routing::DocumentRouting::legacy_scaled(
        shards,
        shape.partition,
        shape.routing_shards,
    );
    // ALLOC: one number per shard visited.
    let only: Option<Vec<u32>> = layout
        .ok()
        .and_then(|l| l.shards_for_search(&values))
        .map(|set| set.into_iter().collect());
    (count, only)
}
