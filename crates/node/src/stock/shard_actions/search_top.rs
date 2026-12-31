//! The top a query phase answers: stock's `TopDocs` (`TopFieldDocs` for a
//! sorted search) from what the engines found, and the checks that refuse a
//! top the coordinator would merge wrong.

use oss_stock_wire::search::{FieldDoc, ScoreDoc, TopDocs, TopHits, TotalHits};
use oss_transport::exception::RemoteException;

use super::search::Plan;
use super::{Top, refuse};

/// `track_total_hits: true`, as the source carries it.
const TRACK_ALL: i32 = i32::MAX;
/// `track_total_hits: false`: no total is counted, so 0 stands for one.
const TRACK_NONE: i32 = -1;

pub(super) fn total(top: &Top) -> TotalHits {
    TotalHits {
        value: i64::try_from(top.total).unwrap_or(i64::MAX),
        lower_bound: !top.exact,
    }
}

pub(super) fn top_docs(top: &Top) -> Result<TopDocs, RemoteException> {
    // ALLOC: one doc a hit, at most the window the source reader bounds.
    let mut docs = Vec::with_capacity(top.scores.len());
    for (at, score) in top.scores.iter().enumerate() {
        let doc = i32::try_from(at)
            .map_err(|_| refuse::illegal_state("a top past an int of hits".to_owned()))?;
        docs.push(ScoreDoc { doc, score: *score });
    }
    let hits = match &top.sorted {
        None => TopHits::Scores(docs),
        // A sorted search answers `TopFieldDocs`, an empty one included, so
        // the coordinator merges every shard by the same keys.
        Some(sorted) => TopHits::Fields {
            // ALLOC: one field a sort key, once a query phase.
            fields: sorted.fields.clone(),
            docs: docs
                .into_iter()
                .zip(&sorted.values)
                .map(|(doc, values)| FieldDoc {
                    // ALLOC: one value a key of a hit, at most the window.
                    fields: values.clone(),
                    doc,
                })
                .collect(),
        },
    };
    Ok(TopDocs {
        total: total(top),
        max_score: top.max_score.unwrap_or(f32::NAN),
        hits,
    })
}

/// Refuses a top the coordinator would merge wrong: more hits than the
/// window; by score, scores out of order or not numbers, or a best score
/// that is not the first; sorted, keys that are not the sort's or a hit
/// without its values; a total short of its hits where one is counted, or a lower bound where an
/// exact total was asked; and a timed-out search where partial results are
/// not accepted, as `QueryPhase` throws "Time exceeded".
pub(super) fn check_top(top: &Top, plan: &Plan, partial: bool) -> Result<(), RemoteException> {
    let window = usize::try_from(plan.source.size).unwrap_or(0);
    let bad = |what: String| Err(refuse::illegal_state(what));
    if top.scores.len() > window {
        // ALLOC: one message per failed query phase.
        return bad(format!(
            "the reader answered {} hits for a window of {window}",
            top.scores.len()
        ));
    }
    match (&top.sorted, plan.sort.is_empty()) {
        (None, true) => {
            if !by_score(top) {
                // ALLOC: one message per failed query phase.
                return bad("the reader answered hits out of score order".to_owned());
            }
        }
        (Some(sorted), false) => {
            if sorted.values.len() != top.scores.len()
                || sorted.fields.len() != plan.sort.len()
                || sorted.formats.len() != plan.sort.len()
            {
                // ALLOC: one message per failed query phase.
                return bad("the reader answered sort keys that are not the sort's".to_owned());
            }
        }
        (Some(_), true) | (None, false) => {
            // ALLOC: one message per failed query phase.
            return bad("the reader answered another order than the one asked".to_owned());
        }
    }
    let counted = plan.source.track_total_hits_up_to != Some(TRACK_NONE);
    if counted && top.total < top.scores.len() as u64 {
        // ALLOC: one message per failed query phase.
        return bad("the reader answered a total short of its hits".to_owned());
    }
    if plan.source.track_total_hits_up_to == Some(TRACK_ALL) && !top.exact {
        // ALLOC: one message per failed query phase.
        return bad("the reader answered a lower bound for an exact total".to_owned());
    }
    if top.timed_out && !partial {
        // ALLOC: one message per failed query phase.
        return bad("Time exceeded".to_owned());
    }
    Ok(())
}

/// Whether a top by score has its scores best first, every one a number,
/// and its best score first.
fn by_score(top: &Top) -> bool {
    let ordered = top.scores.iter().all(|s| !s.is_nan())
        && top.scores.windows(2).all(|w| matches!(w, [a, b] if a >= b));
    let best = match (top.scores.first(), top.max_score) {
        (Some(first), Some(max)) => first.to_bits() == max.to_bits(),
        (None, _) => true,
        (Some(_), None) => false,
    };
    ordered && best
}
