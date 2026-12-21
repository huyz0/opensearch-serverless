//! The readers of the quorum logs a take replays
//! (docs/specs/ebs-quorum-takeover D4, D8, D9): over the register and the
//! peers this node's own log uses, sealing within the seal timeout in
//! force at each close, and, for this node's own log, never closing an
//! epoch this process opened.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{NodeLogCommitter, NodeLogTakeover, QuorumSource};
use oss_writer::takeover::PredecessorsFactory;

/// The seal timeout in force now, shared by every reader made.
pub type SealTimeoutNow = Arc<dyn Fn() -> Duration + Send + Sync>;

/// Makes a reader of a predecessor's quorum log for a take.
pub struct QuorumReaders {
    me: String,
    base: String,
    state: Arc<dyn StateStore>,
    link: Arc<dyn LogPeer>,
    own: Arc<NodeLogCommitter>,
    timeout: SealTimeoutNow,
}

impl QuorumReaders {
    /// Readers for node `me`, its registers under `base` in `state`, its
    /// peers over `link`; `own` is this process's quorum committer, whose
    /// epochs a reader of `me`'s log leaves open.
    #[must_use]
    pub fn new(
        (me, base): (&str, &str),
        state: Arc<dyn StateStore>,
        link: Arc<dyn LogPeer>,
        own: Arc<NodeLogCommitter>,
        timeout: SealTimeoutNow,
    ) -> Self {
        Self {
            // ALLOC: one node id, once a node.
            me: me.to_owned(),
            // ALLOC: one key prefix, once a node.
            base: base.to_owned(),
            state,
            link,
            own,
            timeout,
        }
    }

    /// The reader of `writer`'s quorum log.
    #[must_use]
    pub fn of(&self, writer: &str) -> Arc<NodeLogTakeover> {
        let close = CloseConfig {
            seal_timeout: (self.timeout)(),
        };
        let timeout = Arc::clone(&self.timeout);
        let source = QuorumSource::new(
            writer,
            Arc::clone(&self.state),
            &self.base,
            Arc::clone(&self.link),
            close,
        )
        // ALLOC: one closure a reader, a reader kept a predecessor.
        .with_seal_timeout(Box::new(move || timeout()));
        let source = if writer == self.me {
            let own = Arc::clone(&self.own);
            // ALLOC: one closure, the reader of this node's own log.
            source
                .with_own(Box::new(move |nonce| own.quorum_wrote(nonce)))
                .with_own_copy(self.own.quorum_own_copy(forced_warning(&self.me)))
        } else {
            source
        };
        // ALLOC: one reader a predecessor, kept while it is remembered.
        Arc::new(NodeLogTakeover::quorum(source))
    }

    /// These readers as the factory a takeover's predecessors take.
    #[must_use]
    pub fn factory(self) -> PredecessorsFactory {
        // ALLOC: one factory, once a node.
        Box::new(move |writer| Ok(Some(self.of(writer))))
    }
}

/// Warns of each of node `me`'s epochs its take closed on the own copy's
/// proof alone (docs/specs/ebs-own-force-close).
fn forced_warning(me: &str) -> Box<dyn Fn(u64, Option<u64>) + Send + Sync> {
    // ALLOC: one node id, the reader of this node's own log.
    let me = me.to_owned();
    // ALLOC: one closure, the reader of this node's own log.
    Box::new(move |epoch, last| {
        oss_obs::warn!(
            "quorum log epoch closed on the own copy alone",
            writer = me.as_str(),
            epoch = epoch,
            last = last.map_or(-1, |l| i64::try_from(l).unwrap_or(i64::MAX)),
        );
    })
}
