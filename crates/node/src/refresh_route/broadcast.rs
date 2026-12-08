//! The stock broadcast header for a deployment refresh.

use std::collections::BTreeSet;
use std::io::Write;

use oss_rest::{JSON, Length, Response, RestError, write_json_str};
use oss_writer::bulk::IndexInfo;

use crate::writer::RefreshFailure;

const MAX_REASON_BYTES: usize = 1 << 10;

pub(super) fn bounded(error: RefreshFailure) -> RefreshFailure {
    match error {
        RefreshFailure::Failed(mut reason) => {
            if reason.capacity() > MAX_REASON_BYTES {
                let end = reason.floor_char_boundary(MAX_REASON_BYTES);
                reason.truncate(end);
                // ALLOC: at most MAX_REASON_BYTES retained for this failure.
                reason = reason.as_str().to_owned();
            }
            RefreshFailure::Failed(reason)
        }
        RefreshFailure::Unavailable(_) => RefreshFailure::Unavailable(String::new()),
    }
}

pub(super) fn send(
    resp: &mut Response<'_>,
    shards: &[(&IndexInfo, u32)],
    outcomes: &[Option<Result<(), RefreshFailure>>],
) -> Result<(), RestError> {
    let successful = outcomes
        .iter()
        .filter(|result| matches!(result, Some(Ok(()))))
        .count();
    let failed = outcomes
        .iter()
        .filter(|result| failure(result).is_some())
        .count();
    let status = if failed > 0 { 500 } else { 200 };
    let mut out = resp.start(status, Some(JSON), Length::Chunked, &[])?;
    write!(
        out,
        "{{\"_shards\":{{\"total\":{},\"successful\":{successful},\"failed\":{failed}",
        shards.len()
    )?;
    if failed > 0 {
        out.write_all(b",\"failures\":[")?;
        let mut seen = BTreeSet::new();
        for ((index, shard), outcome) in shards.iter().zip(outcomes) {
            let Some(reason) = failure(outcome) else {
                continue;
            };
            // ALLOC: one borrowed index/reason pair per admitted shard failure.
            if !seen.insert((index.name.as_str(), reason)) {
                continue;
            }
            if seen.len() > 1 {
                out.write_all(b",")?;
            }
            write!(out, "{{\"shard\":{shard},\"index\":")?;
            write_json_str(&mut out, &index.name)?;
            out.write_all(b",\"status\":\"INTERNAL_SERVER_ERROR\",\"reason\":{\"type\":\"exception\",\"reason\":")?;
            write_json_str(&mut out, reason)?;
            out.write_all(b"}}")?;
        }
        out.write_all(b"]")?;
    }
    out.write_all(b"}}")?;
    out.finish()
}

fn failure(outcome: &Option<Result<(), RefreshFailure>>) -> Option<&str> {
    match outcome {
        Some(Err(RefreshFailure::Failed(reason))) => Some(reason),
        None => Some("a shard refresh worker failed"),
        _ => None,
    }
}
