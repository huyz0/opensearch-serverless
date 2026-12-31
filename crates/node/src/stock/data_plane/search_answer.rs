//! One shard's answer to a stock shard search, whichever engine ran it: the
//! source converted, the query and the rows of its hits run by the caller,
//! the bytes they hold reserved from the query pool until the answer is
//! dropped, and the sort values shaped as a stock shard answers them.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_reader::dsl::SearchSource;
use oss_reader::failure::SearchError;
use oss_reader::response::Row as Fetched;
use oss_transport::actions::search_shard::MAX_BYTES;
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{Row, SearchAsk, Searched, Top, refuse};
use crate::search_shard_action::{Found, convert};

/// `track_total_hits: false`, as the source carries it.
const TRACK_NONE: i32 = -1;

/// Converts `ask`'s source, runs it with `run`, which reads its hits' rows
/// at once and asks `grow` for the bytes it reads into, and keeps the
/// rows and sort values from `budget`'s query pool.
///
/// # Errors
///
/// A source that cannot run, as an `IllegalArgumentException`; the pool
/// full, or the shard failing, as `run`'s error says (see [`failed`]).
pub(crate) fn answer(
    budget: &MemoryBudget,
    ask: &SearchAsk<'_>,
    run: impl FnOnce(&SearchSource, &dyn Fn(usize) -> io::Result<()>) -> Result<Found, Box<SearchError>>,
) -> Result<Arc<dyn Searched>, RemoteException> {
    let mut source = convert::search_source_sorted(ask.source, ask.sort)
        .map_err(|e| refuse::unsupported(format!("a search source that cannot run: {e}")))?;
    source.set_now(ask.now_millis);
    let full = || RemoteException::rejected("the query pool is full");
    let held = Mutex::new(
        budget
            .try_reserve(Pool::QueryExecution, 0)
            .map_err(|_| full())?,
    );
    let grow = |bytes: usize| {
        let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
        if held.bytes().saturating_add(bytes) > MAX_BYTES {
            return Err(io::Error::other("the answer would pass its limit"));
        }
        held.try_grow(bytes)
            .map_err(|_| io::Error::other("the query pool is full"))
    };
    let mut found = run(&source, &grow).map_err(|e| failed(&e, ask))?;
    let sorted = match found.shapes.take() {
        Some(shapes) => Some(super::search_sort::sorted(
            &shapes,
            std::mem::take(&mut found.sort),
        )?),
        None => None,
    };
    // What the query read into beyond its rows and sort values is let go
    // of; they are held until the context is freed, and only they. The
    // query's own reservation shrinks to them, so they are never
    // uncounted.
    let mut held = held.into_inner().unwrap_or_else(PoisonError::into_inner);
    let values = sorted.as_ref().map_or(0, |s| {
        s.values
            .iter()
            .map(|v| super::search_sort::value_bytes(v))
            .fold(0usize, usize::saturating_add)
    });
    let kept = found
        .rows
        .iter()
        .map(row_bytes)
        .fold(values, usize::saturating_add);
    if kept > MAX_BYTES {
        return Err(refuse::illegal_state(
            "the answer would pass its limit".to_owned(),
        ));
    }
    match held.bytes().checked_sub(kept) {
        Some(spare) => held.shrink(spare),
        None => held
            .try_grow(kept.saturating_sub(held.bytes()))
            .map_err(|_| full())?,
    }
    let max_score = match &sorted {
        Some(sorted) => super::search_sort::max_score(sorted),
        None => found.max_score,
    };
    // `track_total_hits: false` counts nothing: stock answers a total of 0
    // as a lower bound, which the coordinator writes as no total.
    let counted = ask.source.track_total_hits_up_to != Some(TRACK_NONE);
    Ok(Arc::new(Answer {
        top: Top {
            total: if counted { found.total } else { 0 },
            exact: counted && found.exact,
            max_score,
            // A hit sorted by fields carries no score, as
            // `TopFieldCollector` fills none without `track_scores`.
            scores: found
                .rows
                .iter()
                .map(|row| match &sorted {
                    Some(_) => f32::NAN,
                    None => row.score.unwrap_or(f32::NAN),
                })
                .collect(),
            timed_out: false,
            terminated_early: found.terminated_early,
            aggregations: found.aggregations,
            sorted,
        },
        rows: found.rows,
        held,
    }))
}

/// The reader's refusal as the stock exception a shard search fails with:
/// a full pool or tripped breaker is a rejection and a shard the reader
/// does not find is not held, so the coordinator tries another copy; a
/// source it cannot run is an `IllegalArgumentException`; anything else
/// an `IllegalStateException`.
fn failed(e: &SearchError, ask: &SearchAsk<'_>) -> RemoteException {
    let reason = e.failure.reason.clone();
    match e.status {
        429 => RemoteException::rejected(&reason),
        404 => refuse::not_held(ask.shard),
        400..=499 => refuse::unsupported(reason),
        _ => refuse::illegal_state(reason),
    }
}

/// The bytes a row holds.
fn row_bytes(row: &Fetched) -> usize {
    let matched = row.matched.iter().fold(0usize, |n, (name, _)| {
        n.saturating_add(name.len()).saturating_add(4)
    });
    row.id_json
        .len()
        .saturating_add(row.source.len())
        .saturating_add(matched)
}

/// One shard's answer, kept until its fetch phase.
struct Answer {
    top: Top,
    rows: Vec<Fetched>,
    held: Reservation,
}

impl Searched for Answer {
    fn top(&self) -> &Top {
        &self.top
    }

    fn rows(&self, positions: &[usize]) -> Result<Vec<Row>, RemoteException> {
        // ALLOC: one row a position asked, at most the window.
        let mut rows = Vec::with_capacity(positions.len());
        for &at in positions {
            let row = self.rows.get(at).ok_or_else(|| {
                refuse::unsupported(format!("no hit at position {at} of this shard's answer"))
            })?;
            let id = serde_json::from_slice::<String>(&row.id_json)
                .map_err(|_| refuse::illegal_state("a stored id that is not text".to_owned()))?;
            rows.push(Row {
                id,
                source: row.source.clone(),
                matched: row.matched.clone(),
                // The reader's row carries no routing value yet.
                routing: None,
            });
        }
        Ok(rows)
    }

    fn bytes(&self) -> usize {
        self.held.bytes()
    }
}
