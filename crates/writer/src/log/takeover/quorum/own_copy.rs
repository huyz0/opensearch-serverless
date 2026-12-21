//! The reader of this node's own log closing a previous process's epoch on
//! its own copy's proof when no seal quorum answers
//! (docs/specs/ebs-own-force-close).

use oss_cluster::log_ensemble::Ensembles;

use super::QuorumSource;
use crate::log::quorum::{CloseError, close_epoch, close_own_epoch};

/// What the reader of this node's own log asks of the process's quorum log
/// to close a previous process's epoch on the own copy's proof.
pub struct OwnCopy {
    /// The incarnation of the own replica this process holds, once open.
    pub incarnation: Box<dyn Fn() -> Option<[u8; 16]> + Send + Sync>,
    /// Whether a node holds no live lease: its silent replica is gone.
    pub lapsed: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Told the epoch and its last entry after each close made on that
    /// proof alone.
    pub forced: Box<dyn Fn(u64, Option<u64>) + Send + Sync>,
}

impl QuorumSource {
    /// This reader, for this node's own log, closing a previous process's
    /// epoch on the own copy's proof when no seal quorum answers
    /// (docs/specs/ebs-own-force-close). The shards read publish what they
    /// replayed before serving a write, so the epoch's tail does not stay
    /// on that one copy under new writes.
    #[must_use]
    pub fn with_own_copy(mut self, own: OwnCopy) -> Self {
        self.own_copy = Some(own);
        self
    }

    /// Closes `epoch` of the log read: on the own copy's proof too when
    /// this is the node's own log and its replica is open.
    pub(super) fn close_one(&self, register: &Ensembles<'_>, epoch: u64) -> Result<(), CloseError> {
        let config = self.close_config();
        let Some((copy, own)) = self
            .own_copy
            .as_ref()
            .and_then(|c| (c.incarnation)().map(|own| (c, own)))
        else {
            return close_epoch(register, &self.link, &self.node, epoch, config).map(|_| ());
        };
        let closed = close_own_epoch(
            register,
            &self.link,
            (&self.node, epoch),
            config,
            (own, &*copy.lapsed),
        )?;
        if closed.forced {
            (copy.forced)(epoch, closed.last);
        }
        Ok(())
    }
}
