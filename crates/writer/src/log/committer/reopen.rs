//! Whether a shard this process let go of may reopen from its own log
//! (docs/specs/ebs-own-reopen): only once no epoch holding its entries is
//! still open, so a reopen reads them as a successor would, from closed
//! epochs and up to where each close cut them.

use oss_format::ShardKey;

use super::NodeLogCommitter;
use super::backend::{Backend, apply_closed};

/// What a reopen of a shard on this process may do with its own log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnReopen {
    /// This process logged nothing of it unpublished.
    Clean,
    /// Every epoch holding its unpublished entries is closed: it reopens
    /// as a successor of this node, replaying them.
    Ready,
    /// An epoch holding them is still open and could not be ended now (a
    /// window is being written, the log has ended, or the register holds
    /// too many epochs) or not closed: a later try may succeed.
    Busy,
}

impl NodeLogCommitter {
    /// Readies shard `shard` to reopen from this process's own log: when
    /// the epoch being written holds its entries, ends that epoch as a
    /// roll (no open backoff) while no window is queued or being written,
    /// with this lock held so none starts on it, and closes it once the
    /// lock is let go; while windows are queued, asks the append path to
    /// roll it after its next landed append instead. An epoch already
    /// ended is closed, a failed close tried again only after a wait.
    /// Ending takes the log's lock under this one, which an open, a
    /// forget or an idle roll's incarnation calls may hold across a
    /// request: the node's writes wait meanwhile, as behind an upkeep
    /// roll, and only when a shard holding entries reopens. A close costs
    /// two register reads and one write, plus the seal calls to the peers.
    /// On the S3 log, [`OwnReopen::Ready`] when anything is tracked: its
    /// own reopen reads its blobs.
    pub fn reopen_own(&self, shard: &ShardKey) -> OwnReopen {
        if self.last_position(shard).is_none() {
            return OwnReopen::Clean;
        }
        let Backend::Quorum(log) = &self.backend else {
            return OwnReopen::Ready;
        };
        if self.open_holding(shard).is_none() {
            return OwnReopen::Ready;
        }
        let mut inner = self.lock();
        let current = inner.current.filter(|epoch| {
            inner
                .epochs
                .get(epoch)
                .and_then(|state| state.unpublished.get(shard))
                .is_some_and(|runs| !runs.is_empty())
        });
        if let Some(epoch) = current {
            if inner.flushing || !inner.windows.is_empty() {
                // Busy writing other shards: rolled after its next landed
                // append, then closed by the open that follows or a later
                // try.
                log.request_reopen_roll(epoch);
                return OwnReopen::Busy;
            }
            if !log.end_for_reopen(epoch) {
                return OwnReopen::Busy;
            }
            if let Some(state) = inner.epochs.get_mut(&epoch) {
                state.writing = false;
            }
            inner.current = None;
        }
        drop(inner);
        log.close_for_reopen();
        let closed = log.take_closed();
        apply_closed(&mut self.lock(), closed);
        if self.last_position(shard).is_none() {
            return OwnReopen::Clean;
        }
        match self.open_holding(shard) {
            None => OwnReopen::Ready,
            Some(_) => OwnReopen::Busy,
        }
    }

    /// The oldest epoch not closed that holds unpublished entries of
    /// `shard`: the one being written, or one ended and not yet closed.
    fn open_holding(&self, shard: &ShardKey) -> Option<u64> {
        let inner = self.lock();
        inner
            .epochs
            .iter()
            .find(|(_, state)| {
                !state.closed && state.unpublished.get(shard).is_some_and(|r| !r.is_empty())
            })
            .map(|(epoch, _)| *epoch)
    }
}
