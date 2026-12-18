//! A data group's leader exporting for the root's backup round ([ADR 0909]
//! P7): the root group's leader asks, this node answers at once, and a
//! small pool of workers exports and uploads in the background until the
//! root asks again. An export does not go through Raft, so a quiet group
//! stays quiet.
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::backup as sets;
use oss_state::ranges::ROOT;
use oss_transport::actions::state::StateFrame;
use oss_transport::auth::{MAC_HEADER, sender_of};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::wire::{Answer, Ask};
use super::{EXPORT_WAIT, Target, upload};
use crate::state_role::GroupSet;

/// Exports running at once on a node.
const WORKERS: usize = 2;
/// Exports waiting for a worker.
const QUEUE: usize = 64;
/// How long an answer nobody came back for is kept.
const UNTOLD: Duration = EXPORT_WAIT.saturating_mul(2);

// One group's export: running, or its answer kept for the asker.
enum Job {
    Running,
    Done {
        answer: Box<Answer>,
        have: String,
        at: Instant,
        // Whether the asker was given it: an answer is kept until then.
        told: bool,
    },
}

/// The node side of remote exports.
pub struct Exporter {
    groups: Arc<GroupSet>,
    target: Target,
    fingerprint: u64,
    // A finished export answers the same ask again for this long, so a
    // caller cannot force snapshots or uploads faster.
    min_gap: Duration,
    jobs: Mutex<BTreeMap<u64, Job>>,
    tx: Mutex<Option<SyncSender<Ask>>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    // Set by `stop`: queued asks are dropped, not exported.
    stopping: AtomicBool,
}

impl Exporter {
    /// An exporter of this node's `groups` to `target` (`fingerprint`
    /// names it), answering a repeated ask from its last export for
    /// `min_gap`.
    ///
    /// # Errors
    /// No worker thread could be spawned.
    pub fn start(
        groups: Arc<GroupSet>,
        target: Target,
        fingerprint: u64,
        min_gap: Duration,
    ) -> std::io::Result<Arc<Self>> {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let me = Arc::new(Self {
            groups,
            target,
            fingerprint,
            min_gap,
            jobs: Mutex::new(BTreeMap::new()),
            tx: Mutex::new(Some(tx)),
            workers: Mutex::new(Vec::new()),
            stopping: AtomicBool::new(false),
        });
        let rx: Arc<Mutex<Receiver<Ask>>> = Arc::new(Mutex::new(rx));
        for _ in 0..WORKERS {
            let (me2, rx) = (Arc::clone(&me), Arc::clone(&rx));
            let join = thread::Builder::new()
                .name("state-backup-export".to_owned())
                .spawn(move || {
                    loop {
                        let next = rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                        let Ok(ask) = next else { return };
                        if me2.stopping.load(Ordering::Acquire) {
                            return;
                        }
                        // A panic in an export or an upload is that ask's
                        // failure, never a group answering "working" forever.
                        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            me2.work(&ask)
                        }))
                        .unwrap_or_else(|_| Answer::Failed("the export panicked".to_owned()));
                        // ALLOC: one entry a group this node holds.
                        me2.jobs().insert(
                            ask.group,
                            Job::Done {
                                answer: Box::new(answer),
                                have: ask.have_key,
                                at: Instant::now(),
                                told: false,
                            },
                        );
                    }
                })?;
            me.workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(join);
        }
        Ok(me)
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Job>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers `ask`: from a finished export, or by starting one.
    pub fn ask(&self, ask: Ask) -> Answer {
        if ask.target != self.fingerprint {
            return Answer::OtherTarget;
        }
        let Some(service) = self.groups.get(ask.group).and_then(|e| e.slot.get()) else {
            return Answer::NotHeld;
        };
        if service.failed() || service.removed() {
            return Answer::NotHeld;
        }
        if !service.status().leader {
            return Answer::NotLeader;
        }
        let mut jobs = self.jobs();
        let gap = self.min_gap;
        jobs.retain(|_, j| match j {
            Job::Running => true,
            Job::Done { at, told, .. } => at.elapsed() < if *told { gap } else { UNTOLD },
        });
        match jobs.get_mut(&ask.group) {
            Some(Job::Running) => return Answer::Working,
            Some(Job::Done {
                answer, have, told, ..
            }) if *have == ask.have_key => {
                *told = true;
                // ALLOC: one answer, its bounds at most a range's two keys.
                let answer = (**answer).clone();
                // A failure is told once; the next ask tries again.
                if matches!(answer, Answer::Failed(_)) {
                    jobs.remove(&ask.group);
                }
                return answer;
            }
            _ => {}
        }
        let group = ask.group;
        let sent = match self
            .tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            Some(tx) => tx.try_send(ask),
            // Stopping: the asker tries another holder.
            None => return Answer::OtherTarget,
        };
        match sent {
            Ok(()) => {
                // ALLOC: one entry a group this node holds.
                jobs.insert(group, Job::Running);
                Answer::Working
            }
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => Answer::Busy,
        }
    }

    // Exports the group and uploads its snapshot unless the last set has it.
    fn work(&self, ask: &Ask) -> Answer {
        let Some(service) = self.groups.get(ask.group).and_then(|e| e.slot.get()) else {
            return Answer::NotHeld;
        };
        let export = match service.export(EXPORT_WAIT) {
            Ok(e) => e,
            Err(why) => return Answer::Failed(why),
        };
        if export.meta.index < ask.have_index {
            return Answer::Behind;
        }
        let key = sets::object_key(ask.group, &export.meta);
        if key == ask.have_key {
            return Answer::Unchanged(export.range);
        }
        match upload::upload(&self.target, ask.group, key, &export) {
            Ok(entry) => Answer::Done(entry, export.range),
            Err(why) => Answer::Failed(why),
        }
    }

    /// Stops taking asks, drops the queued ones and waits for the workers
    /// (an export in progress finishes).
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let workers =
            std::mem::take(&mut *self.workers.lock().unwrap_or_else(PoisonError::into_inner));
        for w in workers {
            let _ = w.join();
        }
    }
}

/// The exporter a node runs, once its backup target is known.
pub type ExporterSlot = RwLock<Option<Arc<Exporter>>>;

/// Answers [`BACKUP_ACTION`](oss_transport::actions::state::BACKUP_ACTION)
/// for the root group's voters only.
pub struct BackupHandler {
    slot: Arc<ExporterSlot>,
    groups: Arc<GroupSet>,
    // Group 1's voters at boot: a node that does not hold group 1 (a test
    // cluster's, which starts group 1 as a child) knows its askers only
    // from them; a booted node holds group 1 on every voter.
    root: Vec<String>,
}

impl BackupHandler {
    /// A handler over `slot`; `root` are group 1's configured voters.
    #[must_use]
    pub fn new(slot: Arc<ExporterSlot>, groups: Arc<GroupSet>, root: Vec<String>) -> Self {
        Self { slot, groups, root }
    }

    // Whether the request's signed sender is one of group 1's voters.
    fn sent_by_root(&self, request: &Request<'_>) -> bool {
        if let Some(m) = self.groups.get(ROOT).and_then(|e| e.members) {
            return m.voter_of(request).is_some();
        }
        let sender = request
            .variable
            .header(MAC_HEADER)
            .and_then(sender_of)
            .and_then(|s| s.split('/').next());
        sender.is_some_and(|node| self.root.iter().any(|r| r == node))
    }
}

impl Handler for BackupHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let bad = |why| RemoteException::status(why, "BAD_REQUEST");
        let frame = StateFrame::read(&mut Input::new(request.message))
            .map_err(|_| bad("malformed state frame"))?;
        let ask = Ask::decode(&frame.body).ok_or_else(|| bad("malformed export ask"))?;
        if ask.group != frame.group || ask.group == ROOT {
            return Err(bad("an export ask names one data group"));
        }
        if !self.sent_by_root(request) {
            return Err(RemoteException::security(
                "an export is for the root group's voters",
                "FORBIDDEN",
            ));
        }
        let exporter = self
            .slot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let answer = exporter.map_or(Answer::OtherTarget, |e| e.ask(ask));
        StateFrame {
            group: frame.group,
            body: answer.encode(),
            ..StateFrame::default()
        }
        .write(out)
        .map_err(|_| RemoteException::status("answer too large", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};

    #[test]
    fn a_node_that_cannot_export_says_why_and_a_stopped_one_sends_the_asker_on() {
        let store = Arc::new(Emulator::new(1 << 20, 7));
        let target = Target::new(store as Arc<dyn BlobStore>, "bk");
        let groups = Arc::new(GroupSet::default());
        let e = Exporter::start(groups, target, 5, Duration::from_secs(1)).expect("start");
        let ask = |print| Ask {
            group: 9,
            have_index: 0,
            have_key: String::new(),
            target: print,
        };
        assert_eq!(e.ask(ask(6)), Answer::OtherTarget);
        assert_eq!(e.ask(ask(5)), Answer::NotHeld);
        e.stop();
        assert_eq!(e.ask(ask(5)), Answer::NotHeld);
    }

    #[test]
    fn the_fingerprint_names_every_part_of_the_target() {
        use crate::state_role::settings::backup::Target as Named;
        let s3 = |b: &str, p: &str| Named::S3 {
            endpoint: "e".into(),
            bucket: b.into(),
            region: "r".into(),
            base_path: p.into(),
        };
        let a = Target::fingerprint(&s3("ab", "c"));
        assert_eq!(a, Target::fingerprint(&s3("ab", "c")));
        assert_ne!(a, Target::fingerprint(&s3("a", "bc")));
        assert_ne!(a, Target::fingerprint(&Named::Fs("ab".into())));
    }
}
