//! The bound on how long a shard on the quorum write log (an index on
//! node disks, or a hybrid one writing it) may hold log records it has
//! not published (docs/specs/ebs-accept, EA-vi design L): the trim of
//! a quorum log epoch is the lowest unpublished run of any shard in it, so
//! one shard whose publishes keep failing (too few copies confirmed) holds
//! back the whole epoch. Writes to that shard alone are refused 429 once
//! its oldest unpublished write is older than
//! `serverless.wal.node_log.quorum.max_unpublished_millis`; other shards
//! write on. No request.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The bound when the register sets none: ten minutes.
pub const DEFAULT_MILLIS: u64 = 600_000;
/// The node backstop when the register sets none: 16 GiB.
pub const DEFAULT_BYTES: u64 = 16 << 30;
const _: () = assert!(
    crate::quorum_log_setting::MAX_UNPUBLISHED_BYTES.default() == 16 << 30,
    "the setting's default and the role's start differ"
);
const _: () = assert!(
    crate::quorum_log_setting::MAX_UNPUBLISHED_MILLIS.default() == 600_000,
    "the setting's default and the role's start differ"
);

/// The bound, as the register last set it, and what it refused.
pub(in crate::writer) struct Bound {
    millis: AtomicU64,
    refused: AtomicU64,
    /// The node backstop: the bytes the quorum log may hold for shards
    /// that have not published; zero never refuses.
    bytes: AtomicU64,
    refused_node: AtomicU64,
}

impl Default for Bound {
    fn default() -> Self {
        Self {
            millis: AtomicU64::new(DEFAULT_MILLIS),
            refused: AtomicU64::new(0),
            bytes: AtomicU64::new(DEFAULT_BYTES),
            refused_node: AtomicU64::new(0),
        }
    }
}

impl Bound {
    /// Sets the bound; zero refuses nothing.
    pub(in crate::writer) fn set(&self, bound: Duration) {
        let millis = u64::try_from(bound.as_millis()).unwrap_or(u64::MAX);
        self.millis.store(millis, Ordering::Relaxed);
    }

    /// Why a write to a shard whose oldest unpublished write has waited
    /// `waiting` milliseconds is refused, if it is.
    pub(in crate::writer) fn refusal(&self, waiting: Option<u64>) -> Option<String> {
        let bound = self.millis.load(Ordering::Relaxed);
        let waiting = waiting?;
        if bound == 0 || waiting <= bound {
            return None;
        }
        self.refused.fetch_add(1, Ordering::Relaxed);
        // ALLOC: refusal path; one message a group refused.
        Some(format!(
            "this shard has held log records unpublished for {} s, past serverless.wal.node_log.quorum.max_unpublished_millis ({bound} ms): its publishes have not landed (too few copies confirmed?); writes resume once one does",
            waiting / 1_000
        ))
    }

    /// Sets the node backstop; zero refuses nothing.
    pub(in crate::writer) fn set_bytes(&self, bytes: u64) {
        self.bytes.store(bytes, Ordering::Relaxed);
    }

    /// Why every write to the quorum log's shards is refused while it
    /// holds `held` bytes for shards that have not published, if it is.
    pub(in crate::writer) fn node_refusal(&self, held: u64) -> Option<String> {
        let bound = self.bytes.load(Ordering::Relaxed);
        if bound == 0 || held <= bound {
            return None;
        }
        self.refused_node.fetch_add(1, Ordering::Relaxed);
        // ALLOC: refusal path; one message a group refused.
        Some(format!(
            "this node's quorum write log holds {} MiB for shards whose publishes have not landed, past serverless.wal.node_log.quorum.max_unpublished_bytes ({} MiB): writes resume once they publish",
            held >> 20,
            bound >> 20
        ))
    }

    /// Groups refused by the node backstop so far.
    pub(in crate::writer) fn refused_node(&self) -> u64 {
        self.refused_node.load(Ordering::Relaxed)
    }

    /// Whether the bound is off (zero): nothing to look up.
    pub(in crate::writer) fn off(&self) -> bool {
        self.millis.load(Ordering::Relaxed) == 0
    }

    /// Groups refused so far.
    pub(in crate::writer) fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_wait_past_the_bound_is_refused_and_zero_refuses_nothing() {
        let bound = Bound::default();
        assert_eq!(bound.refusal(None), None, "nothing waits");
        assert_eq!(bound.refusal(Some(DEFAULT_MILLIS)), None, "at the bound");
        let reason = bound.refusal(Some(DEFAULT_MILLIS + 1)).expect("past it");
        assert!(reason.contains("600 s"), "{reason}");
        assert!(reason.contains("max_unpublished_millis"), "{reason}");
        bound.set(Duration::from_secs(1));
        assert!(bound.refusal(Some(1_001)).is_some());
        bound.set(Duration::ZERO);
        assert_eq!(bound.refusal(Some(u64::MAX)), None, "off");
        assert_eq!(bound.refused(), 2);
    }

    #[test]
    fn a_staged_commits_writes_keep_their_age_until_its_register_lands() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicU64;

        use oss_blob::{BlobStore, Emulator};
        use oss_writer::publish::lazy::Policy;

        let clock = Arc::new(AtomicU64::new(0));
        let ticking = Arc::clone(&clock);
        let store = Arc::new(Emulator::new(1 << 20, 1)) as Arc<dyn BlobStore>;
        let publishing = crate::writer::Publishing::new(
            crate::meta_registers::MetaRegisters::default(),
            store,
            "",
            "n",
            Policy::new(1_000, 0, 250),
            Box::new(move || ticking.load(Ordering::SeqCst)),
        );
        // ALLOC: test key.
        let key = ("u1".to_owned(), 0);
        assert_eq!(publishing.waiting_millis(&key), None);
        clock.store(100, Ordering::SeqCst);
        publishing.written(&key);
        clock.store(500, Ordering::SeqCst);
        publishing.stage_pending(&key, None, 3);
        publishing.published(&key, 3);
        clock.store(2_100, Ordering::SeqCst);
        assert_eq!(
            publishing.waiting_millis(&key),
            Some(2_000),
            "staged, aged from the write"
        );
        publishing.written(&key);
        assert_eq!(
            publishing.waiting_millis(&key),
            Some(2_000),
            "the older wins"
        );
        publishing.take_pending(&key, None);
        publishing.published(&key, 4);
        assert_eq!(publishing.waiting_millis(&key), None, "the register landed");
        publishing.set_age(&key, oss_writer::publish::lazy::PublishAge::Never);
        publishing.written(&key);
        clock.store(9_999_999, Ordering::SeqCst);
        assert_eq!(publishing.waiting_millis(&key), None, "refresh -1");
    }
}
