//! Stock's per-index merge policy keys, `index.merge.policy.*`: checked at
//! create and on update with stock's bounds and messages, and read from the
//! descriptor into an index's [`IndexMergePolicy`]. Three are read; three
//! more are accepted, stored and not read.

use crate::byte_size;

use oss_rest::RestError;
use oss_writer::bulk::IndexMergePolicy;

/// `index.merge.policy.segments_per_tier`: read.
pub(crate) const SEGMENTS_PER_TIER: &str = "index.merge.policy.segments_per_tier";
/// `index.merge.policy.max_merge_at_once`: read.
pub(crate) const MAX_MERGE_AT_ONCE: &str = "index.merge.policy.max_merge_at_once";
/// `index.merge.policy.max_merged_segment`: read.
pub(crate) const MAX_MERGED_SEGMENT: &str = "index.merge.policy.max_merged_segment";
/// `index.merge.policy.floor_segment`: stored, not read (the engine's own
/// 16 MiB floor stays).
pub(crate) const FLOOR_SEGMENT: &str = "index.merge.policy.floor_segment";
/// `index.merge.policy.deletes_pct_allowed`: stored, not read.
pub(crate) const DELETES_PCT_ALLOWED: &str = "index.merge.policy.deletes_pct_allowed";
/// `index.merge.policy.expunge_deletes_allowed`: stored, not read.
pub(crate) const EXPUNGE_DELETES_ALLOWED: &str = "index.merge.policy.expunge_deletes_allowed";

/// Whether `key` is one of the merge policy keys an index may set.
#[cfg(feature = "coordinator")]
pub(crate) fn accepts(key: &str) -> bool {
    matches!(
        key,
        SEGMENTS_PER_TIER
            | MAX_MERGE_AT_ONCE
            | MAX_MERGED_SEGMENT
            | FLOOR_SEGMENT
            | DELETES_PCT_ALLOWED
            | EXPUNGE_DELETES_ALLOWED
    )
}

/// Checks `value` of the merge policy key `key` as stock does; `Ok(false)`
/// for a key that is not one.
///
/// # Errors
///
/// A value stock refuses, with stock's message.
pub(crate) fn check(key: &str, value: &str) -> Result<bool, RestError> {
    let refused = |reason: String| Err(RestError::illegal_argument(reason));
    match key {
        SEGMENTS_PER_TIER => fraction(key, value, 2.0, None).or_else(refused)?,
        DELETES_PCT_ALLOWED => fraction(key, value, 5.0, Some(50.0)).or_else(refused)?,
        EXPUNGE_DELETES_ALLOWED => fraction(key, value, 0.0, None).or_else(refused)?,
        MAX_MERGE_AT_ONCE => whole(key, value, 2).map(|_| ()).or_else(refused)?,
        MAX_MERGED_SEGMENT => {
            size(key, value, "maxMergedSegmentMB must be >=0", |mb| mb >= 0.0).or_else(refused)?
        }
        FLOOR_SEGMENT => {
            size(key, value, "floorSegmentMB must be > 0.0", |mb| mb > 0.0).or_else(refused)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// A byte size as stock's `ByteSizeValue` reads it, then held to what
/// Lucene's tiered policy takes of it in MiB (`ok`), refused with Lucene's
/// message (`what`) otherwise.
fn size(key: &str, value: &str, what: &str, ok: fn(f64) -> bool) -> Result<(), String> {
    let bytes = byte_size::bytes(key, value)?;
    #[allow(clippy::cast_precision_loss, clippy::float_arithmetic)]
    // ARITH: a byte count as MiB, as stock's `getMbFrac`.
    let mb = bytes as f64 / 1_048_576.0;
    if ok(mb) {
        Ok(())
    } else {
        // ALLOC: error path; one message.
        Err(format!("{what} (got {mb:?})"))
    }
}

/// Stock's `Setting.parseDouble`: a number at least `low` and, when given,
/// at most `high`; a value that is not a finite number is refused.
fn fraction(key: &str, value: &str, low: f64, high: Option<f64>) -> Result<(), String> {
    let text = value.trim();
    // Java's `parseDouble` names infinity and NaN only as `Infinity` and
    // `NaN`; Rust also takes `inf`, `nan` and other cases.
    let unsigned = text.trim_start_matches(['+', '-']);
    let spelled = unsigned
        .chars()
        .any(|c| c.is_ascii_alphabetic() && !matches!(c, 'e' | 'E'));
    let java = !spelled || unsigned == "Infinity" || unsigned == "NaN";
    let n: f64 = text
        .parse()
        .ok()
        .filter(|_| java)
        // ALLOC: error path; one message.
        .ok_or_else(|| format!("Failed to parse value [{value}] for setting [{key}]"))?;
    if n.is_infinite() && n > 0.0 {
        // ALLOC: error path; one message.
        return Err(format!(
            "Failed to parse value [{value}] for setting [{key}] must be <= 1.7976931348623157E308"
        ));
    }
    if n.is_nan() || n < low {
        // ALLOC: error path; one message.
        return Err(format!(
            "Failed to parse value [{value}] for setting [{key}] must be >= {low:?}"
        ));
    }
    if let Some(high) = high
        && n > high
    {
        // ALLOC: error path; one message.
        return Err(format!(
            "Failed to parse value [{value}] for setting [{key}] must be <= {high:?}"
        ));
    }
    Ok(())
}

/// Stock's `Setting.parseInt`: a whole number at least `low`.
fn whole(key: &str, value: &str, low: i32) -> Result<i32, String> {
    let n: i32 = value
        .parse()
        // ALLOC: error path; one message.
        .map_err(|_| format!("Failed to parse value [{value}] for setting [{key}]"))?;
    if n < low {
        // ALLOC: error path; one message.
        return Err(format!(
            "Failed to parse value [{value}] for setting [{key}] must be >= {low}"
        ));
    }
    Ok(n)
}

/// The merge policy an index's settings give, `get` answering a key's
/// stored text; a value that does not check is unset.
pub(crate) fn policy(get: impl Fn(&str) -> Option<String>) -> IndexMergePolicy {
    let read = |key: &str| get(key).filter(|v| check(key, v).is_ok());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // A checked fraction is at least 2; the cast saturates and drops the
    // fraction, so 2.5 tiers merge as 2.
    let segments_per_tier = read(SEGMENTS_PER_TIER)
        .and_then(|v| v.trim().parse::<f64>().ok())
        .map(|n| n as u64);
    IndexMergePolicy {
        segments_per_tier,
        max_merge_at_once: read(MAX_MERGE_AT_ONCE).and_then(|v| v.parse::<u64>().ok()),
        max_merged_segment_bytes: read(MAX_MERGED_SEGMENT)
            .and_then(|v| byte_size::bytes(MAX_MERGED_SEGMENT, &v).ok())
            .and_then(|b| u64::try_from(b).ok()),
    }
}

#[cfg(test)]
mod tests;
