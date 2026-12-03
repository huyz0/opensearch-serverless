//! The loop body of a node's index state management: which managed indices
//! this node owns and evaluates, found without polling any index.
//!
//! A refresh (every `refresh_ms`, or when the live nodes change) reads the
//! 256 registry shards and the managed set's marker, and only when the
//! marker moved or the owned set changed the documents of the indices this
//! node owns and their policies. Between refreshes a tick is the clock and
//! the cached records: an index comes due by arithmetic on the `next_eval`
//! its record carries, and the claim and the write happen then.
//!
//! The owner of an index is the one live node with the highest rendezvous
//! weight for its name; when two nodes disagree about who is live the claim
//! register decides which of them evaluates the slot (the due time).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_cluster::placement::{ShardKey, owner};
use oss_ext::doc_sink::DocSink;
use oss_format::DocKind;
use oss_meta::{DocSet, MetaError, ScheduleRegistry};
use serde_json::{Value, json};

mod count;
mod history;

use super::backend::Backend;
use super::evaluate;

/// The registry namespace of this plugin.
pub const NAMESPACE: &str = "ism";

/// The index the steps of managed indices are recorded in.
pub const HISTORY_INDEX: &str = ".opendistro-ism-managed-index-history";

/// How long a claimed slot may go without its outcome written before another
/// evaluation of the index claims a later slot: longer than any action may run.
pub const STEP_TIMEOUT_MS: i64 = 600_000;

/// The one tenant of a deployment, until tenants are placed.
pub const TENANT: &str = "_default_";

/// What a tick did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Whether the registry and the sets were read.
    pub refreshed: bool,
    /// The indices this node evaluated and won the claim for.
    pub evaluated: Vec<String>,
    /// The indices whose claim another node won.
    pub lost: Vec<String>,
}

/// Puts a verified document count in `record` and makes it due at `at`.
fn apply_poke(record: &mut Value, docs: u64, at: i64) {
    record["docs_seen"] = Value::from(docs);
    record["next_eval"] = Value::from(at);
}

struct Owned {
    index: String,
    record: Value,
    policy: Value,
}

#[derive(Default)]
struct State {
    refreshed_at: Option<i64>,
    version: Option<i64>,
    live: Vec<String>,
    registered: bool,
    owned: Vec<Owned>,
    /// Per index: the register generation after this node's last claim, and
    /// the slot of that claim.
    held: HashMap<String, (u64, u64)>,
    /// The slot of each index that is queued or running, so a pass does not
    /// list it twice.
    inflight: HashMap<String, u64>,
    /// Per index: the document count its owner verified and when, until an
    /// evaluation that read it wins its claim; a reload of the records keeps it.
    pokes: HashMap<String, (u64, i64)>,
}

/// A managed index slot this node should evaluate: listed by
/// [`Scheduler::collect`], run by [`Scheduler::execute`].
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The managed index.
    pub index: String,
    /// The slot to claim.
    pub slot: u64,
}

/// Decides, each tick, which managed indices this node evaluates.
pub struct Scheduler {
    registry: ScheduleRegistry,
    managed: DocSet,
    policies: DocSet,
    backend: Arc<dyn Backend>,
    history: Option<Arc<dyn DocSink>>,
    node: String,
    refresh_ms: i64,
    buffer_bytes: usize,
    state: Mutex<State>,
}

/// When the record next needs evaluating: its stored time, else its state's
/// start (an index just attached is due at once); `None` is "not on a time".
fn due_of(record: &Value) -> Option<i64> {
    if record.get("next_eval").is_some() {
        return record["next_eval"].as_i64();
    }
    record["state"]["start_time"].as_i64()
}

impl Scheduler {
    /// A scheduler for node `node` over the managed indices under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base the registry refuses.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        backend: Arc<dyn Backend>,
        node: &str,
        refresh_ms: i64,
        buffer_bytes: usize,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            registry: ScheduleRegistry::in_namespace(Arc::clone(store), base, NAMESPACE)?,
            managed: DocSet::new(Arc::clone(store), base, DocKind::IsmManaged)?,
            policies: DocSet::new(Arc::clone(store), base, DocKind::IsmPolicies)?,
            backend,
            history: None,
            // ALLOC: one copy of the node id, once.
            node: node.to_owned(),
            refresh_ms,
            buffer_bytes,
            state: Mutex::new(State::default()),
        })
    }

    /// Has each step that changes a record leave a document in the history
    /// index through `sink`. A refused write never fails the step.
    #[must_use]
    pub fn with_history(mut self, sink: Arc<dyn DocSink>) -> Self {
        self.history = Some(sink);
        self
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
    /// live (itself included): refresh when due, then evaluate what is due.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the registry, a set or a claim fails.
    pub fn tick(&self, now_ms: i64, live: &[&str]) -> Result<TickReport, MetaError> {
        let mut report = TickReport::default();
        let (refreshed, due) = self.collect(now_ms, live)?;
        report.refreshed = refreshed;
        for (n, candidate) in due.iter().enumerate() {
            if let Err(e) = self.execute_one(candidate, now_ms, &mut report) {
                // The rest were listed and are not run this pass: list them again.
                for rest in due.iter().skip(n.saturating_add(1)) {
                    self.release(rest);
                }
                return Err(e);
            }
        }
        Ok(report)
    }

    /// Tells the scheduler that `index` holds `docs` live documents, as its
    /// owner verified, and makes it due at `now_ms`: its next evaluation reads
    /// the count (`docs_seen`) in its record. Kept in memory only: a node that
    /// dies before that evaluation hears the count again from the writer.
    /// Whether this node owns the index.
    pub fn poke(&self, index: &str, docs: u64, now_ms: i64) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(owned) = state.owned.iter_mut().find(|o| o.index == index) else {
            return false;
        };
        apply_poke(&mut owned.record, docs, now_ms);
        // ALLOC: one entry an index waiting on a count, at most the tenant's managed indices.
        state.pokes.insert(index.to_owned(), (docs, now_ms));
        true
    }

    /// Refreshes when due, then lists the managed indices this node should
    /// evaluate now, each marked in flight. Makes no claim; that is
    /// [`Scheduler::execute`]'s.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the registry or a set cannot be read.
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
            owned,
            held,
            inflight,
            ..
        } = &mut *state;
        let mut found = Vec::new();
        for o in owned.iter() {
            let Some(at) = due_of(&o.record).filter(|at| *at <= now_ms) else {
                continue;
            };
            // A slot whose claim was won and never written (the winner died)
            // is claimed again as a later slot, one per `STEP_TIMEOUT_MS`.
            let slot = u64::try_from(
                at.saturating_add(
                    now_ms
                        .saturating_sub(at)
                        .saturating_mul(1)
                        .div_euclid(STEP_TIMEOUT_MS)
                        .saturating_mul(STEP_TIMEOUT_MS),
                ),
            )
            .unwrap_or(0);
            if held.get(&o.index).is_some_and(|(_, last)| slot <= *last)
                || inflight.get(&o.index).is_some_and(|at| slot <= *at)
            {
                continue;
            }
            inflight.insert(o.index.clone(), slot);
            found.push(Candidate {
                index: o.index.clone(),
                slot,
            });
        }
        Ok((refreshed, found))
    }

    /// Claims and evaluates one listed index; the outcome goes into `report`.
    /// Always clears the in-flight mark. A failure is the claim's or a set's.
    pub fn execute(&self, candidate: &Candidate, now_ms: i64, report: &mut TickReport) {
        // The failure is retried at the next pass, which lists the slot again.
        let _ = self.execute_one(candidate, now_ms, report);
    }

    fn execute_one(
        &self,
        candidate: &Candidate,
        now_ms: i64,
        report: &mut TickReport,
    ) -> Result<(), MetaError> {
        let result = self.claim_and_evaluate(candidate, now_ms, report);
        self.release(candidate);
        result
    }

    fn claim_and_evaluate(
        &self,
        c: &Candidate,
        now_ms: i64,
        report: &mut TickReport,
    ) -> Result<(), MetaError> {
        let hint = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.held.get(&c.index).map(|(g, _)| *g)
        };
        let claim = self.registry.claim(TENANT, &c.index, c.slot, hint)?;
        let owned = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !claim.won {
                // Remembered, so this slot is not claimed again each tick.
                state
                    .held
                    .insert(c.index.clone(), (claim.generation, c.slot));
                report.lost.push(c.index.clone());
                // Another node moved this index; the next pass re-reads the set.
                state.version = None;
                state.refreshed_at = None;
                return Ok(());
            }
            state
                .held
                .insert(c.index.clone(), (claim.generation, c.slot));
            state.pokes.remove(&c.index);
            state
                .owned
                .iter()
                .find(|o| o.index == c.index)
                .map(|o| Owned {
                    index: o.index.clone(),
                    record: o.record.clone(),
                    policy: o.policy.clone(),
                })
        };
        let Some(owned) = owned else {
            return Ok(());
        };
        let mut marker = vec![0u8; self.buffer_bytes];
        let next = self.run(&owned, c.slot, now_ms, &mut marker)?;
        if let Some(next) = next {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(o) = state.owned.iter_mut().find(|o| o.index == c.index) {
                o.record = next;
            }
        }
        report.evaluated.push(c.index.clone());
        Ok(())
    }

    /// Clears the in-flight mark of `candidate`, so it can be listed again.
    pub fn release(&self, candidate: &Candidate) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.inflight.get(&candidate.index) == Some(&candidate.slot) {
            state.inflight.remove(&candidate.index);
        }
    }

    /// Re-reads the record (another writer may have changed it since the
    /// refresh), evaluates it and writes it back if it changed.
    fn run(
        &self,
        owned: &Owned,
        slot: u64,
        now_ms: i64,
        marker: &mut [u8],
    ) -> Result<Option<Value>, MetaError> {
        let mut doc = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
        let Some(n) = self.managed.get(&owned.index, marker, &mut doc)? else {
            return Ok(None);
        };
        let Ok(mut fresh) = serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default())
        else {
            return Ok(None);
        };
        // What is stored now: the outcome is written only over this.
        let stored = fresh.clone();
        // The count the owner verified since the record was written.
        if let Some(docs) = owned.record["docs_seen"].as_u64() {
            fresh["docs_seen"] = Value::from(docs);
        }
        if fresh["enabled"].as_bool() != Some(true)
            || fresh["policy_id"] != owned.record["policy_id"]
        {
            return Ok(None);
        }
        let step = evaluate(&fresh, &owned.policy, now_ms, self.backend.as_ref());
        let mut next = step.record;
        let floor = i64::try_from(slot).unwrap_or(i64::MAX).saturating_add(1);
        next["next_eval"] = step.next_eval.map_or(Value::Null, |t| json!(t.max(floor)));
        if next["deleted"] == true {
            // The index is gone with its record's reason to exist.
            self.managed.delete(&owned.index, marker)?;
            return Ok(None);
        }
        if next == fresh {
            return Ok(Some(next));
        }
        // ALLOC: the document's text, a few hundred bytes.
        let bytes = next.to_string().into_bytes();
        // Fenced: the record is replaced only while it is still the one this
        // evaluation read. A node whose claim lapsed during a slow action, or
        // a change recorded meanwhile (a retry, a new policy), leaves the
        // record as it is and the next evaluation starts from it.
        let mut landed = false;
        let mut body = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
        self.managed
            .update(&owned.index, marker, &mut body, &mut |old| {
                landed = false;
                let same = old
                    .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                    .is_some_and(|now| now == stored);
                landed = same;
                Ok(same.then(|| bytes.clone()))
            })?;
        if !landed {
            return Ok(None);
        }
        self.leave_history(&fresh, &next, now_ms);
        Ok(Some(next))
    }

    fn refresh(&self, state: &mut State, now_ms: i64, live: &[&str]) -> Result<(), MetaError> {
        state.refreshed_at = Some(now_ms);
        // The managed set's own marker says whether anything was ever
        // attached: one read, where the registry's shards would be 256.
        let mut marker = vec![0u8; self.buffer_bytes];
        let current = self.managed.version(&mut marker)?;
        let registered = current > 0;
        let version = registered.then_some(current);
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
        let mut doc = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
        let mut policies: HashMap<String, Value> = HashMap::new();
        for name in self.managed.names(&mut marker)? {
            let key = ShardKey::new(&name, 0);
            if owner(key, live.iter().copied()) != Some(self.node.as_str()) {
                continue;
            }
            let Some(n) = self.managed.get(&name, &mut marker, &mut doc)? else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default())
            else {
                continue;
            };
            if record["enabled"].as_bool() != Some(true) {
                continue;
            }
            let id = record["policy_id"].as_str().unwrap_or_default().to_owned();
            if !policies.contains_key(&id) {
                let mut body = vec![0u8; DocKind::IsmPolicies.max_doc_bytes()];
                let stored = self
                    .policies
                    .get(&id, &mut marker, &mut body)?
                    .and_then(|n| serde_json::from_slice::<Value>(body.get(..n)?).ok());
                policies.insert(
                    id.clone(),
                    stored.map_or(Value::Null, |s| s["policy"].clone()),
                );
            }
            let policy = policies.get(&id).cloned().unwrap_or(Value::Null);
            if policy.is_null() {
                continue;
            }
            let mut record = record;
            if let Some((docs, at)) = state.pokes.get(&name) {
                apply_poke(&mut record, *docs, *at);
            }
            state.owned.push(Owned {
                index: name,
                record,
                policy,
            });
        }
        Ok(())
    }
}

impl crate::job_loop::JobKind for Scheduler {
    type Item = Candidate;

    fn name(&self) -> &'static str {
        "index-state-management"
    }

    fn collect(&self, now_ms: i64, live: &[&str]) -> Vec<Candidate> {
        // A failed read is tried again at the next pass.
        self.collect(now_ms, live)
            .map(|(_, due)| due)
            .unwrap_or_default()
    }

    fn tenant(&self, _: &Candidate) -> String {
        TENANT.to_owned()
    }

    fn execute(&self, item: &Candidate, now_ms: i64) {
        self.execute(item, now_ms, &mut TickReport::default());
    }

    fn release(&self, item: &Candidate) {
        self.release(item);
    }
}
