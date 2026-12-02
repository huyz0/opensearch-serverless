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
use oss_ext::doc_sink::{Doc, DocSink};
use oss_format::DocKind;
use oss_meta::{DocSet, MetaError, ScheduleRegistry};
use serde_json::{Value, json};

use super::backend::Backend;
use super::evaluate;

/// The registry namespace of this plugin.
pub const NAMESPACE: &str = "ism";

/// The index the steps of managed indices are recorded in.
pub const HISTORY_INDEX: &str = ".opendistro-ism-managed-index-history";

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
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut report = TickReport::default();
        let moved = state
            .live
            .iter()
            .map(String::as_str)
            .ne(live.iter().copied());
        let due = state
            .refreshed_at
            .is_none_or(|at| now_ms.saturating_sub(at) >= self.refresh_ms);
        if due || moved {
            self.refresh(&mut state, now_ms, live)?;
            report.refreshed = true;
        }
        let mut marker = vec![0u8; self.buffer_bytes];
        let mut stale = false;
        for i in 0..state.owned.len() {
            let Some(owned) = state.owned.get(i) else {
                break;
            };
            let Some(at) = due_of(&owned.record).filter(|at| *at <= now_ms) else {
                continue;
            };
            let index = owned.index.clone();
            let slot = u64::try_from(at).unwrap_or(0);
            let held = state.held.get(&index).copied();
            if held.is_some_and(|(_, last)| slot <= last) {
                continue;
            }
            let claim = self
                .registry
                .claim(TENANT, &index, slot, held.map(|(g, _)| g))?;
            if !claim.won {
                state.held.remove(&index);
                report.lost.push(index);
                stale = true;
                continue;
            }
            state.held.insert(index.clone(), (claim.generation, slot));
            if let Some(next) = self.run(&state.owned[i], slot, now_ms, &mut marker)? {
                state.owned[i].record = next;
            }
            report.evaluated.push(index);
        }
        if stale {
            // Another node moved this index; the next tick re-reads the set.
            state.version = None;
            state.refreshed_at = None;
        }
        Ok(report)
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
        let Ok(fresh) = serde_json::from_slice::<Value>(doc.get(..n).unwrap_or_default()) else {
            return Ok(None);
        };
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
        self.managed
            .put_counted(&owned.index, &bytes, false, marker)?;
        self.leave_history(&fresh, &next, now_ms);
        Ok(Some(next))
    }

    /// One history document when what a step did (state, action, step or
    /// message) is not what the record said before.
    fn leave_history(&self, before: &Value, after: &Value, now_ms: i64) {
        let Some(sink) = &self.history else {
            return;
        };
        let same = ["state", "action", "step", "info", "retry_info"]
            .iter()
            .all(|k| before[*k] == after[*k]);
        if same {
            return;
        }
        let doc = json!({"managed_index_meta_data": {
            "index": after["index"], "index_uuid": after["index_uuid"],
            "policy_id": after["policy_id"], "state": after["state"],
            "action": after["action"], "step": after["step"],
            "retry_info": after["retry_info"], "info": after["info"]},
            "history_timestamp": now_ms});
        // ALLOC: one document a changed step, a few hundred bytes.
        let source = doc.to_string().into_bytes();
        // Best effort: a history that cannot be written must not hold the step.
        let _ = sink.index(HISTORY_INDEX, &[Doc { id: None, source }]);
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
            state.owned.push(Owned {
                index: name,
                record,
                policy,
            });
        }
        Ok(())
    }
}
