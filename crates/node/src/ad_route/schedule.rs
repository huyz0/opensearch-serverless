//! The loop body of a node's anomaly detection: which detectors this node
//! owns and runs, found without polling any detector.
//!
//! A tick costs nothing between refreshes. A refresh (every `refresh_ms`, or
//! when the live nodes change) reads the detector set's marker (one request:
//! a deployment with no detector pays that and nothing more) and, only when the marker moved or the owned set changed,
//! the documents of the detectors this node owns. Between refreshes a tick
//! is the clock and the cached documents: a detector's slot comes due by
//! arithmetic, and the claim and the search happen then.
//!
//! The owner of a detector is the one live node with the highest rendezvous
//! weight for its id, so a model stays on one node; when two nodes disagree
//! about who is live the claim register decides which runs the slot.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_cluster::placement::{ShardKey, owner};
use oss_format::DocKind;
use oss_meta::{DocSet, MetaError};
use serde_json::Value;

use super::run::{Outcome, RunError, Runner};

/// What a tick did.
#[derive(Debug, Default)]
pub struct TickReport {
    /// Whether the detector set was read.
    pub refreshed: bool,
    /// The runs that happened, by detector id; undue detectors are left out.
    pub outcomes: Vec<(String, Outcome)>,
    /// The runs that failed, by detector id.
    pub failed: Vec<(String, RunError)>,
}

struct Owned {
    id: String,
    detector: Value,
}

#[derive(Default)]
struct State {
    refreshed_at: Option<i64>,
    /// The detector set's change count when the owned set was read.
    version: Option<i64>,
    /// The live nodes the owned set was computed for.
    live: Vec<String>,
    /// Whether the detector set has any change.
    registered: bool,
    owned: Vec<Owned>,
    /// The detectors queued or running, so a pass does not list one twice.
    inflight: HashSet<String>,
}

/// A detector slot this node should run: listed by [`Scheduler::collect`],
/// run by [`Scheduler::execute`].
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The detector's id.
    pub id: String,
}

/// Decides, each tick, which detectors this node runs.
pub struct Scheduler {
    runner: Runner,
    set: DocSet,
    node: String,
    refresh_ms: i64,
    buffer_bytes: usize,
    state: Mutex<State>,
}

impl Scheduler {
    /// A scheduler for node `node` over the detectors under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base the detector set refuses.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        runner: Runner,
        node: &str,
        refresh_ms: i64,
        buffer_bytes: usize,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            runner,
            set: DocSet::new(Arc::clone(store), base, DocKind::AdDetectors)?,
            // ALLOC: one copy of the node id, once.
            node: node.to_owned(),
            refresh_ms,
            buffer_bytes,
            state: Mutex::new(State::default()),
        })
    }

    /// The runner this scheduler drives.
    pub fn runner(&self) -> &Runner {
        &self.runner
    }

    /// Has the next tick read the registry and the monitors again, whatever
    /// the refresh period says: a peer told this node they changed. Costs
    /// nothing until that tick.
    pub fn refresh_soon(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refreshed_at = None;
    }

    /// One pass at `now_ms` with `live` the nodes this node believes are
    /// live (itself included): refresh when due, then run what is due.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the detector set cannot be read.
    pub fn tick(&self, now_ms: i64, live: &[&str]) -> Result<TickReport, MetaError> {
        let mut report = TickReport::default();
        let (refreshed, due) = self.collect(now_ms, live)?;
        report.refreshed = refreshed;
        for candidate in &due {
            self.execute(candidate, now_ms, &mut report);
        }
        Ok(report)
    }

    /// Refreshes when due, then lists the detectors that are due now and not
    /// already queued or running, each marked in flight. Makes no request
    /// beyond the refresh; the claim is [`Runner::run`]'s.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the detector set cannot be read.
    pub fn collect(&self, now_ms: i64, live: &[&str]) -> Result<(bool, Vec<Candidate>), MetaError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let moved = state
            .live
            .iter()
            .map(String::as_str)
            .ne(live.iter().copied());
        let due = state
            .refreshed_at
            .is_none_or(|at| now_ms.saturating_sub(at) >= self.refresh_ms);
        let refreshed = due || moved;
        if refreshed {
            self.refresh(&mut state, now_ms, live)?;
        }
        let State {
            owned, inflight, ..
        } = &mut *state;
        let mut found = Vec::new();
        for o in owned.iter() {
            if !inflight.contains(&o.id) && self.runner.is_due(&o.id, &o.detector, now_ms) {
                inflight.insert(o.id.clone());
                found.push(Candidate { id: o.id.clone() });
            }
        }
        Ok((refreshed, found))
    }

    /// Runs one listed detector and records what came of it in `report`.
    /// Always clears the in-flight mark.
    pub fn execute(&self, candidate: &Candidate, now_ms: i64, report: &mut TickReport) {
        let detector = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .owned
                .iter()
                .find(|o| o.id == candidate.id)
                .map(|o| o.detector.clone())
        };
        if let Some(detector) = detector {
            match self.runner.run(&candidate.id, &detector, now_ms) {
                Ok(Outcome::NotDue) => {}
                Ok(outcome) => report.outcomes.push((candidate.id.clone(), outcome)),
                Err(e) => report.failed.push((candidate.id.clone(), e)),
            }
        }
        self.release(candidate);
    }

    /// Clears the in-flight mark of `candidate`, so it can be listed again.
    pub fn release(&self, candidate: &Candidate) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .inflight
            .remove(&candidate.id);
    }

    fn refresh(&self, state: &mut State, now_ms: i64, live: &[&str]) -> Result<(), MetaError> {
        state.refreshed_at = Some(now_ms);
        let mut marker = vec![0u8; self.buffer_bytes];
        let version = Some(self.set.version(&mut marker)?);
        let registered = version.is_some_and(|v| v > 0);
        let same = state.registered == registered
            && state.version == version
            && state
                .live
                .iter()
                .map(String::as_str)
                .eq(live.iter().copied());
        state.registered = registered;
        // ALLOC: one id a live node, once a refresh.
        state.live = live.iter().map(|n| (*n).to_owned()).collect();
        if same {
            return Ok(());
        }
        state.version = version;
        state.owned.clear();
        if !registered {
            return Ok(());
        }
        let mut doc = vec![0u8; DocKind::AdDetectors.max_doc_bytes()];
        for name in self.set.names(&mut marker)? {
            let key = ShardKey::new(&name, 0);
            if owner(key, live.iter().copied()) != Some(self.node.as_str()) {
                continue;
            }
            let Some(n) = self.set.get(&name, &mut marker, &mut doc)? else {
                continue;
            };
            let Ok(stored) = serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default())
            else {
                continue;
            };
            if stored["job"]["enabled"].as_bool() == Some(true) {
                state.owned.push(Owned {
                    id: name,
                    detector: stored["detector"].clone(),
                });
            }
        }
        Ok(())
    }
}

impl crate::job_loop::JobKind for Scheduler {
    type Item = Candidate;

    fn name(&self) -> &'static str {
        "anomaly-detection"
    }

    fn collect(&self, now_ms: i64, live: &[&str]) -> Vec<Candidate> {
        // A failed read is tried again at the next pass.
        self.collect(now_ms, live)
            .map(|(_, due)| due)
            .unwrap_or_default()
    }

    fn tenant(&self, _: &Candidate) -> String {
        // Detectors have one tenant until tenants are placed.
        super::run::TENANT.to_owned()
    }

    fn execute(&self, item: &Candidate, now_ms: i64) {
        self.execute(item, now_ms, &mut TickReport::default());
    }

    fn release(&self, item: &Candidate) {
        self.release(item);
    }

    fn close(&self) {
        // A graceful stop writes the checkpoints of the models fed since their
        // last one, within the time a stop can spare.
        let _ = self.runner.flush(std::time::Duration::from_secs(5));
    }
}
