//! One search over an index's shards: ask each shard for its hits, merge
//! them, fetch the page from the shards that ranked it, reduce the metric
//! aggregations and write the response.
//!
//! The shards are a port ([`Shards`]): in one process they are the node's
//! readers; a later piece forwards to another node.

use std::fmt::Display;

use oss_reader::aggs::partial::Partial;
use oss_reader::search::Hits;

use crate::fanout::{self, TaskError};
use crate::reduce::aggs::{AggsError, reduce_shards};
use crate::reduce::hits::{MergeError, Merger, ShardAnswer, ShardHit, SortSpec};
use crate::reduce::top_hits::{RenderError, fetch_page, reduce_top_hits, render_page};
use crate::search_fuse::fuse_shards;
use crate::search_nested;
use oss_reader::aggs::metric::top_hits::TopHitsResult;
use oss_reader::aggs::partial::Value;

/// The shards of one search.
pub trait Shards: Sync {
    /// What a shard's query leaves for rendering its hits.
    type Query: Send + Sync;
    /// Why a shard's query or render failed.
    type Error: Send + Display;

    /// The index shard `shard` belongs to.
    fn index(&self, shard: usize) -> &str;

    /// Runs the search's query on `shard`, asking its top `from + size`.
    ///
    /// # Errors
    ///
    /// Whatever kept the shard from answering.
    fn query(&self, shard: usize) -> Result<Self::Query, Self::Error>;

    /// The hits `query` found.
    fn hits<'a>(&self, query: &'a Self::Query) -> &'a Hits;

    /// Replaces the scores of `query`'s hits (in order) with the fused ones;
    /// only a `hybrid` search asks, and a shard of any other kind never
    /// answers one.
    fn set_scores(&self, query: &mut Self::Query, scores: &[f32]) {
        let _ = (query, scores);
    }

    /// Writes the JSON object of each of `positions` among `query`'s hits,
    /// in the order asked.
    ///
    /// # Errors
    ///
    /// Whatever kept the shard from rendering.
    fn render(
        &self,
        shard: usize,
        query: &Self::Query,
        positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, Self::Error>;

    /// The window and sort of the request's top-level `top_hits` named
    /// `name`: `from`, `size` and the sort's directions (by score when
    /// `None`). `None` when the request has no such aggregation, which a
    /// merge of its shards' hits then refuses.
    fn top_hits_window(&self, name: &str) -> Option<TopHitsWindow> {
        let _ = name;
        None
    }

    /// As [`Self::render`], for the hits of a `top_hits` `result` that
    /// `shard` produced (the aggregation's or one bucket's), at `positions`
    /// counted over its `before` then its `hits`.
    ///
    /// # Errors
    ///
    /// Whatever kept the shard from rendering.
    fn render_top_hits(
        &self,
        shard: usize,
        query: &Self::Query,
        result: &TopHitsResult,
        positions: &[usize],
    ) -> Result<Vec<Vec<u8>>, Self::Error>;
}

/// What a `top_hits` asks of the merge of its shards' hits.
#[derive(Clone, Debug)]
pub struct TopHitsWindow {
    /// Hits skipped before the page.
    pub from: usize,
    /// Hits in the page.
    pub size: usize,
    /// The sort keys' directions; by score when `None`.
    pub sorts: Option<Vec<SortSpec>>,
}

/// What a search asks of the merge and the response.
#[derive(Clone, Debug)]
pub struct Params {
    /// Hits skipped before the page.
    pub from: usize,
    /// Hits in the page.
    pub size: usize,
    /// The sort keys' directions; by score when `None`.
    pub sorts: Option<Vec<SortSpec>>,
    /// The total's ceiling (`track_total_hits`); `None` counts every one.
    pub track_total_hits_up_to: Option<i64>,
    /// Whether the response carries the total.
    pub show_total: bool,
    /// Whether the total is written as a bare number (`rest_total_hits_as_int`).
    pub total_as_int: bool,
    /// Whether each aggregation's key carries its type (`typed_keys`).
    pub typed_keys: bool,
    /// How a `hybrid` query's sub-query scores are fused; `Some` exactly when
    /// the search is one.
    pub fusion: Option<oss_reader::fusion::Fusion>,
    /// The sibling pipeline aggregations to compute over the reduced aggregations.
    pub pipelines: Vec<oss_reader::aggs::pipeline::PipelineAgg>,
    /// The `meta` of the top-level aggregations, as `(name, JSON text)`.
    pub metas: Vec<(String, String)>,
    /// How many shards are asked at once.
    pub concurrency: usize,
    /// The `took` the response reports.
    pub took_ms: u64,
    /// Shards ruled out before the fan-out: counted in `_shards` as total,
    /// successful and skipped, never asked.
    pub skipped: usize,
}

/// Why a search has no response.
#[derive(Debug, PartialEq)]
pub enum SearchFailure<E> {
    /// No shard answered; the first shard's error.
    AllFailed {
        /// The first shard's error.
        error: E,
    },
    /// The shards' hits cannot be merged.
    Merge(MergeError),
    /// The shards' aggregations cannot be reduced.
    Aggs(AggsError),
    /// The sub-query scores of a `hybrid` query cannot be fused.
    Fusion(String),
    /// The shards' suggestions cannot be merged: they analysed a text apart.
    Suggest(String),
    /// A shard could not render the hits the page took from it.
    Fetch {
        /// The shard's number.
        shard: usize,
        /// Its error.
        reason: String,
    },
}

/// Runs the search over `shards` shards and writes its response.
///
/// # Errors
///
/// [`SearchFailure`]: every shard failed, the answers do not merge, or a
/// shard could not render its part of the page.
pub fn search<T: Shards>(
    t: &T,
    shards: usize,
    p: &Params,
) -> Result<Vec<u8>, SearchFailure<T::Error>> {
    oss_reader::hits_total::scoped(p.total_as_int, || search_scoped(t, shards, p))
}

/// [`search`] inside the scope of its totals.
fn search_scoped<T: Shards>(
    t: &T,
    shards: usize,
    p: &Params,
) -> Result<Vec<u8>, SearchFailure<T::Error>> {
    // ALLOC: bounded by the shards, the page or the request's aggregations.
    let numbers: Vec<usize> = (0..shards).collect();
    let outcomes = {
        let _fan_out = oss_blob::cost::fan_out();
        fanout::run(p.concurrency, &numbers, |&shard| t.query(shard))
    };
    // ALLOC: one slot a shard.
    let mut queries: Vec<Option<T::Query>> = Vec::with_capacity(shards);
    // ALLOC: one entry a failed shard.
    let mut failures: Vec<(usize, String)> = Vec::new();
    let mut first_error = None;
    for (shard, outcome) in outcomes.into_iter().enumerate() {
        match outcome {
            Ok(query) => queries.push(Some(query)),
            Err(failed) => {
                queries.push(None);
                let reason = match failed {
                    TaskError::Failed(error) => {
                        // ALLOC: bounded by the shards, the page or the request's aggregations.
                        let reason = error.to_string();
                        first_error.get_or_insert(error);
                        reason
                    }
                    // ALLOC: bounded by the shards, the page or the request's aggregations.
                    TaskError::Panicked => "the shard's query panicked".to_owned(),
                };
                failures.push((shard, reason));
            }
        }
    }
    let answered = queries.iter().flatten().count();
    if answered == 0 && shards > 0 {
        return match first_error {
            Some(error) => Err(SearchFailure::AllFailed { error }),
            None => Err(SearchFailure::Fetch {
                shard: 0,
                // ALLOC: bounded by the shards, the page or the request's aggregations.
                reason: "the shard's query panicked".to_owned(),
            }),
        };
    }
    let fused = match &p.fusion {
        Some(fusion) if !fusion.sorted => fuse_shards(t, &mut queries, fusion)?,
        // A sort by fields orders the sub-queries' own hits, with no fusion.
        // ALLOC: empty, nothing is reserved until a hit is pushed.
        Some(_) => Vec::new(),
        // ALLOC: empty, nothing is reserved until a hit is pushed.
        None => Vec::new(),
    };
    let winners = crate::search_fuse::group_winners(t, &queries, &fused);
    let mut merger: Merger<(usize, usize)> = Merger::new(p.from, p.size, p.sorts.clone());
    for (shard, query) in queries.iter().enumerate() {
        let Some(query) = query else { continue };
        let found = t.hits(query);
        let hits = match fused.get(shard).and_then(Option::as_ref) {
            Some(order) => order
                .iter()
                .filter(|&&(at, _)| winners.as_ref().is_none_or(|w| w.contains(&(shard, at))))
                .map(|&(at, score)| ShardHit {
                    score: Some(score),
                    // ALLOC: one entry a hit the shards kept, at most five times the pagination depth.
                    sort: Vec::new(),
                    payload: (shard, at),
                })
                // ALLOC: one entry a hit the shard kept, at most five times its pagination depth.
                .collect(),
            None => found
                .hits
                .iter()
                .enumerate()
                .map(|(at, hit)| ShardHit {
                    score: hit.score,
                    // ALLOC: one copy a merged hit, at most MAX_SORT_KEYS values.
                    sort: hit.sort.to_vec(),
                    payload: (shard, at),
                })
                // ALLOC: one entry a hit the shard kept, at most from + size.
                .collect(),
        };
        let max_score = match fused.get(shard).and_then(Option::as_ref) {
            // A hybrid shard with no hit still reports 0, as the plugin's does.
            Some(order) => Some(order.first().map_or(0.0, |&(_, score)| score)),
            None => found.max_score,
        };
        // With a `min_score` the total counts the fused hits that passed it.
        let (total, exact) = match (fused.get(shard).and_then(Option::as_ref), &p.fusion) {
            (Some(order), Some(f)) if f.min_score.is_some() && !found.hits.is_empty() => {
                (order.len() as u64, true)
            }
            _ => (found.total, found.exact),
        };
        merger
            .absorb(ShardAnswer {
                total,
                exact,
                max_score,
                hits,
                timed_out: false,
                terminated_early: found.terminated_early,
            })
            .map_err(SearchFailure::Merge)?;
    }
    let mut merged = merger
        .finish(p.track_total_hits_up_to)
        .map_err(SearchFailure::Merge)?;
    if p.fusion.as_ref().is_some_and(|f| f.min_score.is_some()) {
        crate::search_fuse::cap_total(&mut merged, p.track_total_hits_up_to);
    }
    // ALLOC: bounded by the shards, the page or the request's aggregations.
    let page: Vec<(usize, usize)> = merged.page.iter().map(|h| h.payload).collect();
    let rendered = fetch_page(&page, p.concurrency, |shard, positions| {
        match queries.get(shard).and_then(Option::as_ref) {
            Some(query) => t.render(shard, query, positions),
            // ALLOC: bounded by the shards, the page or the request's aggregations.
            None => Ok(Vec::new()),
        }
    })
    .map_err(|e| fetch_failure(&e))?;
    let (parts, top_bodies) = reduce_aggregations(t, &queries, p)?;
    oss_reader::aggs::pipeline::script::settle(&parts, &p.pipelines, p.typed_keys).map_err(
        |f| {
            SearchFailure::Aggs(AggsError::Script {
                name: f.name,
                message: f.message,
            })
        },
    )?;
    let suggest = oss_reader::suggest_reduce::reduce(
        queries
            .iter()
            .flatten()
            // ALLOC: each shard's suggestions, bounded by the request's.
            .map(|q| t.hits(q).suggest.clone())
            .collect(),
    )
    .map_err(SearchFailure::Suggest)?;
    let phrase = oss_reader::suggest_phrase_reduce::reduce(
        queries
            .iter()
            .flatten()
            // ALLOC: each shard's suggestions, bounded by the request's.
            .map(|q| t.hits(q).phrase.clone())
            .collect(),
    )
    .map_err(SearchFailure::Suggest)?;
    // ALLOC: the response, bounded by the page's rendered hits.
    let mut out = Vec::new();
    // Writing to a vector cannot fail.
    let _ = write_envelope(
        &mut out,
        p,
        &merged,
        &rendered,
        &failures,
        (shards, answered),
        t,
        (&parts, &top_bodies, &suggest, &phrase),
    );
    Ok(out)
}

/// The failure a render error is.
fn fetch_failure<E: Display, T>(e: &RenderError<E>) -> SearchFailure<T> {
    match e {
        RenderError::Failed { shard, error } => SearchFailure::Fetch {
            shard: *shard,
            // ALLOC: bounded by the shards, the page or the request's aggregations.
            reason: error.to_string(),
        },
        RenderError::Panicked { shard } => SearchFailure::Fetch {
            shard: *shard,
            // ALLOC: bounded by the shards, the page or the request's aggregations.
            reason: "the shard's render panicked".to_owned(),
        },
        RenderError::WrongCount { shard, asked, got } => SearchFailure::Fetch {
            shard: *shard,
            // ALLOC: bounded by the shards, the page or the request's aggregations.
            reason: format!("asked {asked} hits and got {got}"),
        },
    }
}

/// A `top_hits` reduced: its name and its written `"hits":{..}` body.
type TopBody = (String, Vec<u8>);

/// The reduced aggregations and the `top_hits` bodies written with them.
type Reduced = (Vec<Partial>, Vec<TopBody>);

/// The answering shards' aggregations reduced, as the first shard's
/// partials hold their names and formats, and the body of each top-level
/// `top_hits` merged across the shards and fetched from the ones that
/// ranked its page.
fn reduce_aggregations<T: Shards>(
    t: &T,
    queries: &[Option<T::Query>],
    p: &Params,
) -> Result<Reduced, SearchFailure<T::Error>> {
    let answering: Vec<(usize, &T::Query)> = queries
        .iter()
        .enumerate()
        .filter_map(|(shard, q)| q.as_ref().map(|q| (shard, q)))
        // ALLOC: one entry an answering shard.
        .collect();
    // ALLOC: bounded by the shards, the page or the request's aggregations.
    let answers: Vec<&Hits> = answering.iter().map(|(_, q)| t.hits(q)).collect();
    // ALLOC: bounded by the shards, the page or the request's aggregations.
    let mut tops: Vec<TopBody> = Vec::new();
    let mut values: Vec<Vec<_>> = answers
        .iter()
        .map(|h| {
            h.aggregations
                .iter()
                .filter(|a| {
                    !matches!(a.value, Value::TopHits(_)) || t.top_hits_window(&a.name).is_none()
                })
                // ALLOC: one entry an aggregation of the request.
                .map(|a| (a.name.clone(), a.value.clone()))
                .collect()
        })
        // ALLOC: bounded by the shards, the page or the request's aggregations.
        .collect();
    for (list, (shard, _)) in values.iter_mut().zip(&answering) {
        for (_, value) in list {
            search_nested::tag_origins(value, *shard);
        }
    }
    let mut reduced = reduce_shards(&values).map_err(SearchFailure::Aggs)?;
    for (_, value) in &mut reduced {
        search_nested::finish(
            value,
            p.concurrency,
            &|name| t.top_hits_window(name),
            &|shard, result, positions| match queries.get(shard).and_then(Option::as_ref) {
                Some(query) => t.render_top_hits(shard, query, result, positions),
                // ALLOC: empty.
                None => Ok(Vec::new()),
            },
        )?;
    }
    let first = answers.first().map(|h| &h.aggregations);
    // ALLOC: bounded by the shards, the page or the request's aggregations.
    let mut names: Vec<&str> = Vec::new();
    for h in &answers {
        for a in &h.aggregations {
            if matches!(a.value, Value::TopHits(_))
                && t.top_hits_window(&a.name).is_some()
                && !names.contains(&a.name.as_str())
            {
                names.push(&a.name);
            }
        }
    }
    for name in names {
        let Some(window) = t.top_hits_window(name) else {
            continue;
        };
        // The answering shards that hold this aggregation, with their results.
        // ALLOC: bounded by the shards, the page or the request's aggregations.
        let mut owners: Vec<usize> = Vec::new();
        // ALLOC: bounded by the shards, the page or the request's aggregations.
        let mut results = Vec::new();
        for ((shard, _), h) in answering.iter().zip(&answers) {
            if let Some(Value::TopHits(top)) = h
                .aggregations
                .iter()
                .find(|a| a.name == name)
                .map(|a| &a.value)
            {
                owners.push(*shard);
                results.push((**top).clone());
            }
        }
        let merged = reduce_top_hits(&results, window.from, window.size, window.sorts)
            .map_err(SearchFailure::Merge)?;
        let body = render_page(&merged, p.concurrency, |at, positions| {
            let shard = owners.get(at).copied().unwrap_or(usize::MAX);
            match queries.get(shard).and_then(Option::as_ref) {
                Some(query) => match results.get(at) {
                    Some(result) => t.render_top_hits(shard, query, result, positions),
                    // ALLOC: empty.
                    None => Ok(Vec::new()),
                },
                // ALLOC: error path only.
                None => Ok(Vec::new()),
            }
        })
        .map_err(|e| fetch_failure(&e))?;
        // The writer takes the body by name; the value only marks the kind.
        // ALLOC: bounded by the shards, the page or the request's aggregations.
        reduced.push((
            name.to_owned(),
            Value::TopHits(Box::new(
                oss_reader::aggs::metric::top_hits::TopHitsResult::empty(),
            )),
        ));
        // ALLOC: bounded by the shards, the page or the request's aggregations.
        tops.push((name.to_owned(), body));
    }
    let parts = reduced
        .into_iter()
        .map(|(name, value)| Partial {
            format: first
                .and_then(|f| f.iter().find(|a| a.name == name))
                .map(|a| a.format)
                .unwrap_or(oss_reader::aggs::partial::Format::Raw),
            name,
            value,
        })
        // ALLOC: one entry an aggregation of the request.
        .collect();
    Ok((parts, tops))
}

#[path = "search_envelope.rs"]
mod envelope;
use envelope::write_envelope;
