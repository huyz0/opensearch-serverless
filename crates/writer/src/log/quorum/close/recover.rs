//! Recovery inside a sealed epoch (docs/specs/ebs-quorum-takeover T1
//! step 3, D1, D2): `L` is the highest `last` a seal quorum answered, and
//! each answered replica behind it is filled from its own next entry with
//! the bytes another answered replica holds. A replica accepts a
//! recovered entry only where it holds nothing or the same bytes, so two
//! successors recovering at once write the same thing.

use oss_quorum_log::{MAX_RUN_BYTES, MAX_RUN_ENTRIES, ReadEnd, ReadRange, Run};

use super::{Answer, CloseError, Closed};
use crate::log::quorum::LogPeer;

/// Fills the answered replicas up to `L`: the close's outcome.
pub(super) fn recover(
    link: &dyn LogPeer,
    writer: &str,
    epoch: u64,
    answers: &[Answer],
) -> Result<Closed, CloseError> {
    let Some(last) = answers.iter().filter_map(|a| a.sealed.last).max() else {
        return Ok(Closed::default());
    };
    let lac = answers.iter().filter_map(|a| a.sealed.lac).max();
    let mut closed = Closed {
        last: Some(last),
        ..Closed::default()
    };
    // ALLOC: one end a replica, at most a fragment's three.
    let mut ends: Vec<Option<u64>> = answers.iter().map(|a| a.sealed.last).collect();
    // ALLOC: one read's entries, at most MAX_RUN_BYTES past its first
    // entry (a frame is at most MAX_FRAME), reused for every read.
    let mut buf = Vec::new();
    for (t, target) in answers.iter().enumerate() {
        if ends.get(t).copied().flatten() >= Some(last) {
            continue;
        }
        // A replica holding the epoch goes on from its own last entry; one
        // holding nothing of it starts where the holders' runs start.
        // A replica's trim is at most its last entry plus one, so going on
        // from `last + 1` is never below what it keeps.
        let (mut next, start) = match (target.sealed.start, target.sealed.last) {
            (Some(start), Some(held)) => (held.saturating_add(1), start),
            _ => {
                // The holder of `L` keeps every entry from its trim (at
                // most the confirmed entry plus one) to `L`; below that,
                // entries are published.
                let Some(base) = source(answers, t, last)
                    .and_then(|(i, _)| answers.get(i))
                    .and_then(Answer::run)
                    .map(|(base, _)| base)
                else {
                    closed.skipped = closed.skipped.saturating_add(1);
                    continue;
                };
                (base, base)
            }
        };
        while next <= last {
            let Some((i, held)) = source(answers, t, next) else {
                if lac.is_some_and(|c| next <= c) {
                    // Confirmed, so on a write quorum, and below what
                    // every answered holder keeps: published or on a
                    // replica that did not answer. Left for repair.
                    closed.skipped = closed.skipped.saturating_add(1);
                    break;
                }
                return Err(fail(format_args!("no answered replica holds entry {next}")));
            };
            let from = answers
                .get(i)
                .ok_or_else(|| fail(format_args!("no source")))?;
            let to = held.min(last);
            let read = link
                .read(
                    &from.node,
                    &ReadRange {
                        writer,
                        epoch,
                        from: next,
                        to,
                        max_bytes: MAX_RUN_BYTES,
                        headers: false,
                    },
                    Some(from.incarnation),
                    &mut buf,
                )
                .map_err(|e| fail(format_args!("reading {next} from {}: {e}", from.node)))?
                .map_err(|r| fail(format_args!("reading {next} from {}: {r:?}", from.node)))?;
            if read.entries.is_empty() || matches!(read.end, ReadEnd::Lacks(_)) {
                return Err(fail(format_args!(
                    "{} answered holding entries {next} to {to} and lacks them",
                    from.node
                )));
            }
            // The entries must run one by one from `next`: recovery writes
            // them by ordinal, and a peer answering otherwise is not used.
            let in_order = read
                .entries
                .iter()
                .zip(next..)
                .all(|((ordinal, range), want)| {
                    *ordinal == want && buf.get(range.clone()).is_some()
                });
            if !in_order {
                return Err(fail(format_args!(
                    "{} answered entries out of order from {next}",
                    from.node
                )));
            }
            let mut rest = read.entries.as_slice();
            while !rest.is_empty() {
                let mut bytes = 0usize;
                let take = rest
                    .iter()
                    .take(MAX_RUN_ENTRIES)
                    .take_while(|(_, range)| {
                        bytes = bytes.saturating_add(range.len());
                        bytes <= MAX_RUN_BYTES
                    })
                    .count()
                    .max(1);
                let (run, after) = rest.split_at(take.min(rest.len()));
                rest = after;
                let ranges = run.iter().filter_map(|(_, range)| buf.get(range.clone()));
                // ALLOC: one slice a frame, at most MAX_RUN_ENTRIES.
                let frames: Vec<&[u8]> = ranges.collect();
                let first = run.first().map_or(next, |(o, _)| *o);
                let through = run.last().map_or(next, |(o, _)| *o);
                let answer = link
                    .recover_run(
                        &target.node,
                        &Run {
                            writer,
                            epoch,
                            incarnation: target.incarnation,
                            start,
                            first,
                            lac: None,
                            trim: 0,
                            frames: &frames,
                        },
                    )
                    .map_err(|e| {
                        fail(format_args!("recovering {first} to {}: {e}", target.node))
                    })?;
                if let Some(refusal) = answer.refusal {
                    return Err(fail(format_args!(
                        "{} refused recovered entries from {first}: {refusal:?}",
                        target.node
                    )));
                }
                if answer.through != Some(through) {
                    return Err(fail(format_args!(
                        "{} recovered through {:?}, not {through}",
                        target.node, answer.through
                    )));
                }
                closed.recovered = closed
                    .recovered
                    .saturating_add(u64::try_from(run.len()).unwrap_or(u64::MAX));
                if let Some(end) = ends.get_mut(t) {
                    *end = Some(through);
                }
                next = through.saturating_add(1);
            }
        }
    }
    if lac < Some(last) {
        let holders = ends.iter().filter(|end| **end >= Some(last)).count();
        closed.one_copy = holders < 2;
    }
    Ok(closed)
}

/// The answered replica other than `t` holding entry `at`, the one
/// holding most past it first, with the last entry it holds.
fn source(answers: &[Answer], t: usize, at: u64) -> Option<(usize, u64)> {
    answers
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != t)
        .filter_map(|(i, a)| a.run().map(|(base, last)| (i, base, last)))
        .filter(|(_, base, last)| *base <= at && at <= *last)
        .max_by_key(|(_, _, last)| *last)
        .map(|(i, _, last)| (i, last))
}

fn fail(why: std::fmt::Arguments<'_>) -> CloseError {
    // ALLOC: one message, when the close fails.
    CloseError::Recovery(why.to_string())
}
