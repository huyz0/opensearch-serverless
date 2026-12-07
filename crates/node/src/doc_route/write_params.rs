//! The acknowledgement parameters of the write APIs, `timeout` and
//! `wait_for_active_shards`: read and checked as stock reads them, then
//! left without effect. A shard has one writer and the object store is the
//! durability, so a write never waits for a copy count and never times out
//! waiting for one.

use oss_rest::{Request, RestError};

use crate::time_value::time_millis;

/// Refuses a `timeout` or `wait_for_active_shards` that stock refuses.
pub(crate) fn check_ack(req: &Request<'_>) -> Result<(), RestError> {
    if let Some(value) = req.param("timeout") {
        timeout(&value)?;
    }
    if let Some(value) = req.param("wait_for_active_shards") {
        active_shards(&value)?;
    }
    Ok(())
}

/// A time value, or `-1` (no timeout).
fn timeout(value: &str) -> Result<(), RestError> {
    if value == "-1" {
        return Ok(());
    }
    time_millis("timeout", value).map(|_| ())
}

/// `all`, `default` or a whole number from 0, as `ActiveShardCount` reads it.
pub(crate) fn active_shards(value: &str) -> Result<(), RestError> {
    if matches!(value, "all" | "default") || value.parse::<u32>().is_ok() {
        return Ok(());
    }
    // ALLOC: error path; the message names the value.
    Err(RestError::illegal_argument(format!(
        "cannot parse ActiveShardCount[{value}]"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counts_stock_reads_are_accepted() {
        for good in ["all", "default", "0", "1", "3"] {
            assert!(active_shards(good).is_ok(), "{good}");
        }
        for bad in ["", "maybe", "-1", "1.5", "ALL"] {
            assert!(active_shards(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_timeouts_stock_reads_are_accepted() {
        for good in ["5m", "500ms", "1m", "0", "-1", "30s"] {
            assert!(timeout(good).is_ok(), "{good}");
        }
        for bad in ["", "soon", "5", "-2", "1x"] {
            assert!(timeout(bad).is_err(), "{bad}");
        }
    }
}
