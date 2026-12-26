//! How many reads a writer's restore of a commit has in flight at once:
//! `serverless.writer.restore.read_fanout`, one bound for every restore on
//! the node.

use std::sync::atomic::{AtomicUsize, Ordering};

use oss_types::settings::{IntSetting, Scope, Setting};

/// [`READ_FANOUT`]'s default.
pub const FANOUT_DEFAULT: i32 = 16;
/// [`READ_FANOUT`]'s least value: serial reads.
pub const FANOUT_LEAST: i32 = 1;
/// [`READ_FANOUT`]'s greatest value.
pub const FANOUT_MOST: i32 = 64;

/// `serverless.writer.restore.read_fanout`: one more than the helper reads
/// the restores of one node share; each restore also reads on its own
/// thread, so reads in flight are at most the helpers plus the restores.
/// At 1 a restore reads each blob's span once, in order, as it always did.
/// Read at start.
pub const READ_FANOUT: IntSetting = IntSetting::new(
    "serverless.writer.restore.read_fanout",
    FANOUT_DEFAULT,
    FANOUT_LEAST,
    FANOUT_MOST,
    Scope::Node,
    "How many helper reads a node's writer restores share when shards open, plus one: each \
     restore reads on its own thread and takes helpers while fewer than this less one are out \
     node-wide. Files over 16 MiB are read in 16 MiB ranged parts (one GET a part). 1 reads \
     each blob once, in order, as before. Read at node start.",
);

/// The writer restore's settings.
pub static SETTINGS: &[&Setting] = &[READ_FANOUT.setting()];

/// The node's read fan-out: every restore reads on its own thread, and takes
/// helper threads only while fewer than `fanout - 1` are out node-wide, never
/// waiting for one.
#[derive(Debug)]
pub struct ReadFanout {
    fanout: usize,
    helpers: AtomicUsize,
}

impl ReadFanout {
    /// A fan-out of `fanout` reads, held to the setting's 1 to 64.
    #[must_use]
    pub fn new(fanout: usize) -> Self {
        Self {
            fanout: fanout.clamp(
                usize::try_from(FANOUT_LEAST).unwrap_or(1),
                usize::try_from(FANOUT_MOST).unwrap_or(1),
            ),
            helpers: AtomicUsize::new(0),
        }
    }

    /// Reads in order, one at a time: a restore as it was before fan-out.
    #[must_use]
    pub fn serial() -> Self {
        Self::new(1)
    }

    /// The fan-out.
    #[must_use]
    pub fn fanout(&self) -> usize {
        self.fanout
    }

    /// Takes a helper when one is free; `None` when all are out.
    pub(super) fn helper(&self) -> Option<Helper<'_>> {
        let most = self.fanout.saturating_sub(1);
        self.helpers
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |out| {
                (out < most).then(|| out.saturating_add(1))
            })
            .ok()
            .map(|_| Helper { fanout: self })
    }

    /// Helpers out now, node-wide.
    #[cfg(test)]
    pub(super) fn out(&self) -> usize {
        self.helpers.load(Ordering::Acquire)
    }
}

/// One helper taken from a [`ReadFanout`], given back when dropped.
#[derive(Debug)]
pub(super) struct Helper<'a> {
    fanout: &'a ReadFanout,
}

impl Drop for Helper<'_> {
    fn drop(&mut self) {
        let _ = self
            .fanout
            .helpers
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |out| {
                Some(out.saturating_sub(1))
            });
    }
}
