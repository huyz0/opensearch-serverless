//! The live node's own quorum log, covered (docs/specs/ebs-quorum-upkeep
//! U3, own node): closed epochs this process's forgets never settle (an
//! earlier process's, or ones holding runs of a shard taken from here) go
//! once every shard they name is published.
//!
//! Looked at only while the register, as the log last read it, keeps a
//! closed epoch below its highest that an earlier process opened (any, once
//! it holds half its bound), and only once the same one stayed for a wait
//! (ten minutes, doubling to six hours while nothing goes), so an idle node,
//! or one whose epochs its own forgets settle, makes no request. A try
//! first reads the register to check no newer process of the node id
//! writes (deposing this one if so), then fences the own log through the readers the node's takes share (the
//! live epoch is never sealed), judges each named shard, takes those whose
//! head an earlier process of the node still holds, and when every shard is
//! published forgets the register's closed epochs on the read judged.

use std::sync::{Arc, Mutex, PoisonError};

use oss_janitor::node_log::{Collector, FencedLog, OwnJudged};
use oss_writer::takeover::{LogClass, Predecessors};

use super::super::WriterRole;
use super::super::dead_logs::Fenced;

/// The first wait before a closed epoch that stayed is looked at.
pub const FIRST_WAIT_MILLIS: i64 = 10 * 60 * 1000;
/// The longest wait between tries while nothing goes.
pub const MAX_WAIT_MILLIS: i64 = 6 * 60 * 60 * 1000;
/// The most shards one try takes.
pub const MAX_TAKES: usize = 16;

/// What one try did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OwnReport {
    /// Shards the own log named that an earlier process held, taken now.
    pub taken: usize,
    /// Of those, the takes that failed (retried by the next try or a write).
    pub take_failed: usize,
    /// Every named shard was published.
    pub published: bool,
    /// The register's closed epochs were forgotten.
    pub forgotten: bool,
    /// Epochs this process stopped tracking because of it.
    pub untracked: usize,
    /// Why the try failed, if it did.
    pub failed: Option<String>,
}

/// When the own log is looked at next.
#[derive(Debug, Default)]
struct Due {
    /// The lowest closed epoch below the highest, when last seen.
    oldest: Option<u64>,
    at: i64,
    wait: i64,
}

/// The own node's coverage of its quorum log.
pub struct OwnCover {
    role: Arc<WriterRole>,
    predecessors: Arc<Predecessors>,
    node_id: String,
    ephemeral: String,
    due: Mutex<Due>,
}

impl OwnCover {
    /// The coverage of node `node_id`'s quorum log, running as process
    /// `ephemeral`: taking through `role`, reading through `predecessors`
    /// (the readers the role's opener shares).
    #[must_use]
    pub fn new(
        role: Arc<WriterRole>,
        predecessors: Arc<Predecessors>,
        node_id: &str,
        ephemeral: &str,
    ) -> Self {
        Self {
            role,
            predecessors,
            // ALLOC: two names, once a node.
            node_id: node_id.to_owned(),
            ephemeral: ephemeral.to_owned(),
            due: Mutex::new(Due::default()),
        }
    }

    /// Whether a try is due at `now_millis`: the register, as the log last
    /// read it, kept the same lowest closed epoch below its highest since
    /// the wait began. No request.
    pub fn due(&self, now_millis: i64) -> bool {
        let oldest = self.role.quorum_settling();
        let mut due = self.due.lock().unwrap_or_else(PoisonError::into_inner);
        if oldest.is_none() || oldest != due.oldest {
            *due = Due {
                oldest,
                at: now_millis.saturating_add(FIRST_WAIT_MILLIS),
                wait: FIRST_WAIT_MILLIS,
            };
            return false;
        }
        now_millis >= due.at
    }

    /// One try at `now_millis`, judging through `collector` with `buf`.
    pub fn run(&self, collector: &Collector<'_>, buf: &mut [u8], now_millis: i64) -> OwnReport {
        let (node, ephemeral) = (self.node_id.as_str(), self.ephemeral.as_str());
        let judge = |log: &dyn FencedLog| {
            collector
                .judge_own(node, ephemeral, log, buf)
                .map_err(|e| e.to_string())
        };
        self.run_judging(judge, now_millis)
    }

    /// One try at `now_millis`, each shard the fenced log names judged by
    /// `judge`: what is published, and which shards to take first.
    pub fn run_judging(
        &self,
        judge: impl FnOnce(&dyn FencedLog) -> Result<OwnJudged, String>,
        now_millis: i64,
    ) -> OwnReport {
        let mut report = OwnReport::default();
        let progressed = match self.attempt(judge, &mut report) {
            Ok(progressed) => progressed,
            Err(why) => {
                report.failed = Some(why);
                false
            }
        };
        let mut due = self.due.lock().unwrap_or_else(PoisonError::into_inner);
        due.wait = if progressed {
            FIRST_WAIT_MILLIS
        } else {
            due.wait.saturating_mul(2).min(MAX_WAIT_MILLIS)
        };
        due.at = now_millis.saturating_add(due.wait);
        report
    }

    /// Whether the try made progress: a shard taken or epochs forgotten.
    fn attempt(
        &self,
        judge: impl FnOnce(&dyn FencedLog) -> Result<OwnJudged, String>,
        report: &mut OwnReport,
    ) -> Result<bool, String> {
        // A newer process of this node id may be writing: then nothing is
        // sealed or taken from it (this process's log ends instead).
        if !self.role.quorum_still_current() {
            return Err("not this node's current quorum log writer (deposed, never opened an epoch, or the register unread)".to_owned());
        }
        let log = match self.predecessors.of_class(&self.node_id, LogClass::Quorum) {
            Ok(Some(log)) => log,
            Ok(None) => return Err("this node reads no quorum write log".to_owned()),
            Err(e) => return Err(e.to_string()),
        };
        // A reader kept from an earlier take or try: the register may have
        // moved since its fence.
        log.refresh().map_err(|e| e.to_string())?;
        log.fence_all().map_err(|e| e.to_string())?;
        // Taken once, here: a take sharing the reader may fence it afresh
        // while this judgment runs, and the forget is refused then.
        let Some(judged) = log.fenced_generation() else {
            return Err("the own quorum log fenced at no register read".to_owned());
        };
        let fenced = Fenced(Arc::clone(&log), Some(judged));
        let judgment = judge(&fenced)?;
        report.published = judgment.published;
        for shard in judgment.take.iter().take(MAX_TAKES) {
            let info = shard
                .index_name
                .as_deref()
                .and_then(|name| self.role.index_info(name))
                .filter(|info| info.uuid.as_str() == &*shard.index_uuid);
            let held = info.is_some_and(|info| self.role.hold(&info, shard.shard).is_ok());
            if held {
                report.taken = report.taken.saturating_add(1);
            } else {
                report.take_failed = report.take_failed.saturating_add(1);
            }
        }
        if !judgment.published {
            return Ok(report.taken > 0);
        }
        let Some(forgot) = log.forget_fenced(judged).map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        report.forgotten = true;
        report.untracked = self.role.quorum_forgotten(&forgot);
        Ok(true)
    }
}
