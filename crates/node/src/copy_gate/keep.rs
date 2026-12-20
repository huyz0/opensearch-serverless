//! A drain's ask and a shard's backoff after a verdict.

use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::copies::WriterCopy;
use oss_transport::actions::copy_confirm::CopyFile;
use oss_writer::publish::GateVerdict;

use super::window::{CAP, Window};
use super::{BACKOFF_FIRST, BACKOFF_MOST, ShardGate};

impl ShardGate {
    /// Asks holders to keep the commit at `key` whose extents are `files`,
    /// besides `writer`'s copy, within `budget` and the time the bytes a
    /// holder is sent take at the pace (at most [`CAP`]), whatever the mode
    /// and with no backoff, under the rule these gates hold now: a drain's
    /// ask (docs/specs/ebs-drain).
    pub fn keep(
        &self,
        writer: WriterCopy<'_>,
        key: (u64, u64),
        files: &Arc<[CopyFile]>,
        budget: Duration,
    ) -> GateVerdict {
        let config = self.gates.config();
        let window = Window::new(Instant::now(), budget.min(CAP), CAP, config.rate).bulk();
        self.decide_files(self.rule(&config), writer, key, files, window, 0)
    }

    /// [`Self::keep`] for a shard on node disks, asked by a repair or a
    /// drain: the gate learns the mode, no writer's copy counts (a live
    /// lease does not show the commit's writer still holds it), and each
    /// holder asked copies from `named` (the commit's confirmed holders and
    /// writer, as its register names them), this node first when it
    /// `holds` the shard, then the holders it remembers, then the ranking.
    pub fn keep_on_disks(
        &self,
        (key, files): ((u64, u64), &Arc<[CopyFile]>),
        budget: Duration,
        (named, holds): (&[String], bool),
    ) -> GateVerdict {
        {
            let mut disks = self.disks.lock().unwrap_or_else(PoisonError::into_inner);
            disks.on = Some(true);
            // ALLOC: at most the manifest's holders and its writer, a repair's
            // or drain's ask.
            disks.named = Some((named.to_vec(), holds));
        }
        self.keep(WriterCopy::Absent, key, files, budget)
    }

    /// Settles the shard's backoff after `verdict`.
    pub(super) fn settle(&self, verdict: GateVerdict) {
        let mut state = self.state();
        if verdict == GateVerdict::Enough {
            state.backoff = None;
            return;
        }
        if verdict == GateVerdict::Short {
            let wait = state.backoff.map_or(BACKOFF_FIRST, |(_, w)| {
                w.saturating_mul(2).min(BACKOFF_MOST)
            });
            state.backoff = Instant::now().checked_add(wait).map(|until| (until, wait));
        }
    }
}
