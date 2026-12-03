//! A node's count watch: the table of the shards its writer holds, the
//! reports it sends, and what a commit, a watch, an open shard and an answer
//! each do to them.

use std::sync::{Arc, Mutex, PoisonError};

use oss_format::CommitManifest;
use oss_transport::actions::threshold::{ThresholdRequest, ThresholdResponse};
use oss_transport::actions::watch::{WatchRequest, WatchResponse};

use super::WatchTable;

/// Sends a report to the owner of its index without waiting: the answer comes
/// back through [`CountWatch::answered`].
pub trait Reporter: Send + Sync {
    /// Queues `request` for the owner of its index.
    fn report(&self, request: ThresholdRequest);
}

/// The watches of a node's shards and where its reports go.
pub struct CountWatch {
    table: Mutex<WatchTable>,
    reporter: Arc<dyn Reporter>,
    clock: fn() -> u64,
}

impl CountWatch {
    /// A watch reporting through `reporter`, at the time `clock` gives in
    /// milliseconds.
    pub fn new(reporter: Arc<dyn Reporter>, clock: fn() -> u64) -> Self {
        Self {
            table: Mutex::new(WatchTable::default()),
            reporter,
            clock,
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, WatchTable> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the owner's watch of a shard this node holds, whose last commit
    /// holds `docs` when known, and reports at once when that is at or above
    /// the threshold.
    pub fn watch(&self, request: &WatchRequest, docs: Option<u64>) -> WatchResponse {
        let now = (self.clock)();
        let report = {
            let mut table = self.table();
            table.expire(now);
            table.on_watch(
                &request.index,
                &request.uuid,
                request.shard,
                request.threshold,
                now,
            );
            docs.and_then(|d| table.on_commit(&request.uuid, request.shard, d))
        };
        if let Some(report) = report {
            self.reporter.report(report);
        }
        WatchResponse { held: true }
    }

    /// A commit of the shard was published with `manifest`: reports when its
    /// count reached the threshold. A manifest that does not say its count
    /// reports nothing.
    pub fn committed(&self, uuid: &str, shard: i32, manifest: &[u8]) {
        if self.table().is_empty() {
            return;
        }
        let Some(docs) = CommitManifest::parse(manifest)
            .ok()
            .and_then(|m| u64::try_from(m.docs).ok())
        else {
            return;
        };
        let report = self.table().on_commit(uuid, shard, docs);
        if let Some(report) = report {
            self.reporter.report(report);
        }
    }

    /// A shard was opened here, holding `docs`: asks the owner whether it
    /// waits on a count, so a restart or a takeover rebuilds the watch.
    pub fn opened(&self, index: &str, uuid: &str, shard: i32, docs: u64) {
        self.reporter.report(ThresholdRequest {
            index: index.to_owned(),
            uuid: uuid.to_owned(),
            shard,
            docs,
        });
    }

    /// The owner's answer to `request`.
    pub fn answered(&self, request: &ThresholdRequest, answer: ThresholdResponse) {
        let now = (self.clock)();
        self.table()
            .on_answer(&request.index, &request.uuid, request.shard, answer, now);
    }

    /// The shard was closed or released here.
    pub fn closed(&self, uuid: &str, shard: i32) {
        self.table().forget(uuid, shard);
    }
}

#[cfg(test)]
#[path = "count_tests.rs"]
mod tests;
