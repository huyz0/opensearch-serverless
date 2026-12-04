//! `index.number_of_replicas`: whether a count above 0 is accepted and
//! ignored, or refused.
//!
//! A shard has one writer and its durability comes from the object store, so
//! a replica count has nothing to act on and nothing stores it: an index
//! always reads back 0. Stock clients (Logstash, Beats, setup scripts) send 1
//! on every index and template, so by default the count is accepted. An
//! operator who wants the refusal back turns the switch off. The switch is
//! process-wide, set once at start by the node, as the Painless one is.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::route::resolve::Refusal;

static ACCEPT: AtomicBool = AtomicBool::new(true);

/// Sets whether a replica count above 0 is accepted and ignored.
pub fn set_accepted(on: bool) {
    ACCEPT.store(on, Ordering::Relaxed);
}

/// Whether a replica count above 0 is accepted and ignored.
#[must_use]
pub fn accepted() -> bool {
    ACCEPT.load(Ordering::Relaxed)
}

/// The refusal for a count above 0 while the switch is off.
fn refused() -> Refusal {
    Refusal::new(
        501,
        "unsupported_setting",
        "number_of_replicas is not supported: a shard has one writer and its durability comes from \
the object store, not from replica copies. Readers are added by scaling search nodes, not by \
setting a replica count",
    )
}

/// Checks a requested `index.number_of_replicas` as stock parses it (a whole
/// number from 0) and refuses a count above 0 only when the switch is off.
///
/// # Errors
///
/// A 400 for a value that is not a whole number from 0, a 501 for a count
/// above 0 with the switch off.
pub fn check(value: &str) -> Result<(), Refusal> {
    let Ok(count) = value.parse::<u32>() else {
        return Err(Refusal::new(
            400,
            "illegal_argument_exception",
            // ALLOC: one message, bounded by the value.
            format!(
                "Failed to parse value [{value}] for setting [index.number_of_replicas] must be >= 0"
            ),
        ));
    };
    if count > 0 && !accepted() {
        return Err(refused());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_is_a_whole_number_and_above_zero_follows_the_switch() {
        // One test holds both values: the switch is process-wide.
        set_accepted(true);
        for good in ["0", "1", "5"] {
            assert!(check(good).is_ok(), "{good}");
        }
        for bad in ["", "-1", "1.5", "many"] {
            assert_eq!(check(bad).expect_err(bad).status, 400, "{bad}");
        }
        set_accepted(false);
        assert!(check("0").is_ok());
        assert_eq!(check("1").expect_err("off").status, 501);
        set_accepted(true);
    }
}
