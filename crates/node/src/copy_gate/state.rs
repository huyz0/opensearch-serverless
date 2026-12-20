//! What a shard's gate keeps between commits.

use std::time::{Duration, Instant};

use super::plan::{self, Remembered};

/// What a shard's gate keeps between commits.
#[derive(Debug, Default)]
pub(super) struct State {
    /// What each holder last confirmed in full, least recent first.
    pub(super) remembered: Vec<(String, Remembered)>,
    /// The nodes a successor named as sources for the commit it opened
    /// from, at most MAX_CONFIRM_SOURCES: let go of after its first
    /// publish, unless asked for it.
    pub(super) taken_from: Vec<String>,
    /// Holders not asked first until the instant.
    pub(super) cooling: Vec<(String, Instant)>,
    /// Not ready until the instant; the wait that set it.
    pub(super) backoff: Option<(Instant, Duration)>,
    /// The commit last asked about and every holder asked for it.
    pub(super) asked: Option<(plan::Key, Vec<String>)>,
    /// The commit last found enough and the holders that confirmed it.
    pub(super) confirmed: Option<(plan::Key, Vec<String>)>,
    /// The commit whose round found enough: what lets a shard on node disks
    /// release the nodes it stopped asking (release.rs).
    pub(super) enough_at: Option<plan::Key>,
    /// Spares with an ask still out, at most the spare count.
    pub(super) spares: Vec<String>,
    /// What the writer's own copy last kept in full (self_keep.rs).
    pub(super) own: Option<Remembered>,
    /// The key a take last kept this shard's published commit at.
    pub(super) taken: Option<plan::Key>,
    /// The last round found no holder with a copy (found_none.rs).
    pub(super) found_none: bool,
    /// The keys of the latest claims asked (docs/specs/metadata-on-state
    /// AC-51), at most [`CLAIMS`]: a request at one carries the claim flag.
    pub(super) claims: Vec<plan::Key>,
}

/// The most claim keys a gate remembers: a take's, and the claim sets a
/// drain hands on, at most one a generation of the two it keeps.
const CLAIMS: usize = 4;

impl super::ShardGate {
    /// Asks every later request at `key` as a claim: a take's, or a claim
    /// set a drain hands to other holders.
    pub(crate) fn note_claim(&self, key: plan::Key) {
        let mut state = self.state();
        if state.claims.contains(&key) {
            return;
        }
        if state.claims.len() >= CLAIMS {
            state.claims.remove(0);
        }
        // ALLOC: at most CLAIMS keys.
        state.claims.push(key);
    }

    /// Whether a request at `key` is a claim's.
    pub(super) fn claims(&self, key: plan::Key) -> bool {
        self.state().claims.contains(&key)
    }
}
