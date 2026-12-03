//! What a shard's writer remembers of the owner's count watch: the per-shard
//! document count at which to tell the owner (`internal:serverless/ism/watch`),
//! kept in memory only.
//!
//! The owner sends the watch on entering a state that waits on a count and
//! repeats it while the index waits, so a lost message, a restart or a takeover
//! costs one repeat. A writer reports level-triggered: at every commit whose
//! count is at or above the threshold until the owner answers settled or
//! names a higher count. An unrefreshed watch expires, so an index that left
//! the state costs nothing after a while.

use std::collections::HashMap;

use oss_transport::actions::threshold::{ThresholdRequest, ThresholdResponse};

/// How long a watch stands without the owner repeating it, in milliseconds:
/// three of the owner's repeat periods.
pub const WATCH_TTL_MS: u64 = 15 * 60 * 1000;

struct Entry {
    index: String,
    threshold: u64,
    expires_ms: u64,
}

/// The watches of the shards a node's writer holds.
#[derive(Default)]
pub struct WatchTable {
    entries: HashMap<(String, i32), Entry>,
}

impl WatchTable {
    /// Notes the owner's watch of `shard` of the index `uuid`, standing until
    /// `now_ms` plus [`WATCH_TTL_MS`]. A repeat sets the owner's threshold
    /// again.
    pub fn on_watch(&mut self, index: &str, uuid: &str, shard: i32, threshold: u64, now_ms: u64) {
        let expires_ms = now_ms.saturating_add(WATCH_TTL_MS);
        // ALLOC: one entry a watched shard, dropped when it settles or expires.
        self.entries.insert(
            (uuid.to_owned(), shard),
            Entry {
                index: index.to_owned(),
                threshold,
                expires_ms,
            },
        );
    }

    /// The report to send when the shard's commit holds `docs`, if it is at
    /// or above the threshold.
    pub fn on_commit(&self, uuid: &str, shard: i32, docs: u64) -> Option<ThresholdRequest> {
        let entry = self.entries.get(&(uuid.to_owned(), shard))?;
        (docs >= entry.threshold).then(|| ThresholdRequest {
            index: entry.index.clone(),
            uuid: uuid.to_owned(),
            shard,
            docs,
        })
    }

    /// Applies the owner's answer to a report of `shard`: settled drops the
    /// watch, and a higher count replaces the threshold. An answer that is
    /// not settled starts a watch when the report was a hello and none stands.
    pub fn on_answer(
        &mut self,
        index: &str,
        uuid: &str,
        shard: i32,
        answer: ThresholdResponse,
        now_ms: u64,
    ) {
        let key = (uuid.to_owned(), shard);
        if answer.settled {
            self.entries.remove(&key);
        } else if let Some(entry) = self.entries.get_mut(&key) {
            entry.threshold = entry.threshold.max(answer.next);
        } else {
            self.on_watch(index, uuid, shard, answer.next, now_ms);
        }
    }

    /// Drops a shard's watch: its writer let go of it.
    pub fn forget(&mut self, uuid: &str, shard: i32) {
        self.entries.remove(&(uuid.to_owned(), shard));
    }

    /// Drops the watches the owner has not repeated by `now_ms`.
    pub fn expire(&mut self, now_ms: u64) {
        self.entries.retain(|_, e| e.expires_ms > now_ms);
    }

    /// How many shards are watched.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no shard is watched.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

mod count;
mod handler;
mod link;
mod send;
mod watch_link;

pub use count::{CountWatch, Reporter};
pub use handler::{LastDocs, WatchHandler};
pub use link::{
    LocalAnswer, LocalOwner, QueuedReporter, Sending, ThresholdLink, TransportThresholdLink,
};
pub use send::{LocalWatch, Parts, REMIND_MS, Shapes, Waits, WatchLink, Watcher};
pub use watch_link::TransportWatchLink;

#[cfg(test)]
mod tests;
