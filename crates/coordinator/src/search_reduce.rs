//! The reduce steps of a search that the merge leaves to the shards' own
//! partials: the aggregations of the answering shards and a render failure.

use std::fmt::Display;

use oss_reader::aggs::partial::{Partial, Value};
use oss_reader::search::Hits;

use crate::reduce::aggs::reduce_shards;
use crate::reduce::top_hits::{RenderError, reduce_top_hits, render_page};
use crate::search::{Params, SearchFailure, Shards};
use crate::search_nested;

/// The failure a render error is.
pub(super) fn fetch_failure<E: Display, T>(e: &RenderError<E>) -> SearchFailure<T> {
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
pub(super) type Reduced = (Vec<Partial>, Vec<TopBody>);

/// The answering shards' aggregations reduced, as the first shard's
/// partials hold their names and formats, and the body of each top-level
/// `top_hits` merged across the shards and fetched from the ones that
/// ranked its page.
pub(super) fn reduce_aggregations<T: Shards>(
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
