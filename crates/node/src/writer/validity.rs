//! Whether this node may act as a shard holder right now: its own lease
//! has not run out by its own clock. The answer is a comparison of two
//! numbers, no I/O, so a read or write can ask it every time (docs/specs/
//! lease-heartbeat, holder self-fence).
//!
//! A node paused past its lease wakes up before its renewal tick has run;
//! until the tick lets go of the shards, this refuses what would be served
//! from an engine a taker may have moved past.

use std::sync::{Arc, OnceLock};

use oss_writer::bulk::{ItemResult, Planned};

/// What answers whether the node's lease still stands.
type Standing = Arc<dyn Fn() -> bool + Send + Sync>;

/// The node's lease check, set once at boot; none means always valid.
#[derive(Default)]
pub(super) struct Validity(OnceLock<Standing>);

impl super::WriterRole {
    /// Sets the check that says whether this node's lease still stands.
    /// False, and nothing changed, when one is set already.
    pub fn set_lease_standing(&self, standing: Standing) -> bool {
        self.validity.0.set(standing).is_ok()
    }

    /// Whether this node may serve a shard now.
    pub(super) fn lease_standing(&self) -> bool {
        self.validity.0.get().is_none_or(|standing| standing())
    }

    /// The refusal of a write while the lease has run out.
    pub(super) fn lapsed_results(group: &[Planned<'_>]) -> Vec<ItemResult> {
        // ALLOC: one outcome an item of the group.
        group
            .iter()
            .map(|_| ItemResult::Failed {
                status: 503,
                error: oss_rest::Exception::new(
                    "unavailable_shards_exception",
                    "this node's lease has run out; it holds no shard until it renews",
                ),
            })
            .collect()
    }
}
