//! The loop body of a node's alerting: the monitors this node runs, each run
//! by the slot it falls in.
//!
//! A tick costs nothing between refreshes. A refresh (every `refresh_ms`, or
//! when the live nodes change) reads the registry's in-use marker (one
//! request, all an idle deployment pays) and, once any monitor was
//! registered, the 256 registry shards, then, for each
//! registered tenant, its monitor index and the bodies this node does not
//! hold yet. Between refreshes a tick is the clock and the cached bodies: a
//! monitor's slot comes due by arithmetic, and the claim and the search
//! happen then.
//!
//! A monitor is tried by the two live nodes with the highest rendezvous
//! weight for it; the claim register decides which of them runs a slot.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_format::MAX_MONITOR_BYTES;
use oss_meta::{MetaError, Monitors, ScheduleRegistry};
use serde_json::Value;

use super::kinds::{cron_of, period_ms};
use super::placement::Placement;
use crate::ad_route::{Timing, latest_due};
use crate::alerting_route::AlertingService;

/// What a tick did.
#[derive(Debug, Default)]
pub struct TickReport {
    /// Whether the registry and the indexes were read.
    pub refreshed: bool,
    /// The runs this node made, as `tenant/monitor` and the slot.
    pub ran: Vec<(String, u64)>,
    /// The slots another node claimed first, as `tenant/monitor`.
    pub lost: Vec<(String, u64)>,
    /// The runs that failed, as `tenant/monitor` and the reason.
    pub failed: Vec<(String, String)>,
}

struct Owned {
    tenant: String,
    id: String,
    /// The content key of the body held, to see a replacement.
    content: String,
    version: i64,
    /// The period's length; zero for a cron schedule.
    period_ms: i64,
    /// The cron schedule, when it has one.
    cron: Option<Cron>,
    /// This node is the second to try the monitor, not the first.
    backup: bool,
    body: Value,
}

/// A cron schedule and the next time it matches that this node has not run.
struct Cron {
    expression: String,
    timezone: String,
    next: Option<i64>,
}

#[derive(Default)]
struct State {
    refreshed_at: Option<i64>,
    live: Vec<String>,
    owned: Vec<Owned>,
    /// The generation and slot of this node's last claim of each monitor.
    claims: HashMap<String, (u64, u64)>,
    /// The slot of each monitor that is queued or running, so a pass does not
    /// list it twice.
    inflight: HashMap<String, u64>,
    /// What the last refresh read, so the next reads only what moved.
    cache: super::rev_cache::RevCache,
}

/// A monitor slot this node should try: found by [`Scheduler::collect`], run
/// by [`Scheduler::execute`].
#[derive(Clone, Debug)]
pub struct Candidate {
    /// `tenant/monitor`.
    pub name: String,
    /// The tenant of the monitor.
    pub tenant: String,
    /// The monitor's id.
    pub id: String,
    /// The slot to claim.
    pub slot: u64,
    /// A cron monitor's window end; 0 for a period.
    cron_end: i64,
    /// Whether this node is a backup that reads the claim before it writes.
    waits: bool,
}

/// What claiming and running one slot came to.
enum Outcome {
    Ran,
    Lost,
    /// The monitor left the owned set between listing and running.
    Gone,
    Failed(String),
}

/// Decides, each tick, which monitors this node runs.
pub struct Scheduler {
    service: AlertingService,
    registry: ScheduleRegistry,
    store: Arc<dyn BlobStore>,
    base: String,
    node: String,
    refresh_ms: i64,
    timing: Timing,
    /// How long a backup claimer waits after a slot is due before it asks;
    /// 0 asks at once, as the primary does.
    backup_grace_ms: i64,
    /// Where the monitors are tried: per monitor, or per registry shard.
    placement: Placement,
    state: Mutex<State>,
}

impl crate::job_loop::JobKind for Scheduler {
    type Item = Candidate;

    fn name(&self) -> &'static str {
        "alerting"
    }

    fn collect(&self, now_ms: i64, live: &[&str]) -> Vec<Candidate> {
        // A failed read is tried again at the next pass.
        self.collect(now_ms, live)
            .map(|(_, due)| due)
            .unwrap_or_default()
    }

    fn tenant(&self, item: &Candidate) -> String {
        item.tenant.clone()
    }

    fn execute(&self, item: &Candidate, now_ms: i64) {
        // The report is for tests; a failed run is the service's to record.
        self.execute(item, now_ms, &mut TickReport::default());
    }

    fn release(&self, item: &Candidate) {
        self.release(item);
    }
}

impl Scheduler {
    /// A scheduler for node `node` over the monitors under `base`, running
    /// them through `service`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base the registry refuses.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        service: AlertingService,
        node: &str,
        refresh_ms: i64,
        timing: Timing,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            service,
            registry: ScheduleRegistry::new(Arc::clone(store), base)?,
            store: Arc::clone(store),
            // ALLOC: one copy of the base and the node id, once.
            base: base.to_owned(),
            node: node.to_owned(),
            refresh_ms,
            timing,
            backup_grace_ms: 0,
            placement: Placement::default(),
            state: Mutex::new(State::default()),
        })
    }

    /// Makes a node that is a monitor's backup claimer wait `millis` after a
    /// slot is due, then read the claim before it tries to write it: when the
    /// primary has claimed, that is one read and no write. 0 is the old
    /// behaviour, both nodes swap at once and the loser's write fails.
    #[must_use]
    pub fn with_backup_grace(mut self, millis: i64) -> Self {
        self.backup_grace_ms = millis.max(0);
        self
    }

    /// Where monitors are tried: `by_shard` places each registry shard on its
    /// `claimers` nodes, which alone read it (`None` keeps every node reading
    /// every shard and a monitor's own top `claimers` trying it).
    #[must_use]
    pub fn with_policy(mut self, by_shard: Option<bool>, claimers: usize) -> Self {
        self.placement = Placement::new(by_shard, claimers);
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
    /// live (itself included): refresh when due, then run what is due.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the registry or an index cannot be read.
    pub fn tick(&self, now_ms: i64, live: &[&str]) -> Result<TickReport, MetaError> {
        let mut report = TickReport::default();
        let (refreshed, due) = self.collect(now_ms, live)?;
        report.refreshed = refreshed;
        for candidate in &due {
            self.execute(candidate, now_ms, &mut report);
        }
        Ok(report)
    }

    /// Refreshes when due, then lists the monitor slots this node should try
    /// now, each marked in flight so a later pass does not list it again
    /// while it waits or runs. No claim is made: that is [`Scheduler::execute`]'s,
    /// made by whoever runs the slot.
    ///
    /// # Errors
    ///
    /// [`MetaError`] when the registry or an index cannot be read.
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
            claims,
            inflight,
            ..
        } = &mut *state;
        let ready = now_ms.saturating_sub(self.timing.wait_ms());
        let mut found = Vec::new();
        for m in owned.iter() {
            // A cron monitor's slot is the minute it matched; a period's is its number.
            let (slot, end) = match &m.cron {
                Some(cron) => match cron.next.filter(|at| *at <= ready) {
                    Some(at) => (u64::try_from(at / 60_000).ok(), at),
                    None => continue,
                },
                None => (
                    latest_due(now_ms, m.period_ms, self.timing),
                    // The period's end, set below once the slot is known.
                    0,
                ),
            };
            let Some(slot) = slot else {
                continue;
            };
            let name = format!("{}/{}", m.tenant, m.id);
            if claims.get(&name).is_some_and(|(_, last)| slot <= *last)
                || inflight.get(&name).is_some_and(|at| slot <= *at)
            {
                continue;
            }
            let waits = m.backup && self.backup_grace_ms > 0;
            if waits {
                let due = match m.cron {
                    Some(_) => end,
                    None => i64::try_from(slot)
                        .unwrap_or(i64::MAX)
                        .saturating_add(1)
                        .saturating_mul(m.period_ms)
                        .saturating_add(self.timing.wait_ms()),
                };
                if now_ms < due.saturating_add(self.backup_grace_ms) {
                    continue;
                }
            }
            inflight.insert(name.clone(), slot);
            found.push(Candidate {
                name,
                tenant: m.tenant.clone(),
                id: m.id.clone(),
                slot,
                cron_end: end,
                waits,
            });
        }
        Ok((refreshed, found))
    }

    /// Claims `candidate`'s slot and, when this node wins it, runs the
    /// monitor; the outcome goes into `report`. Always clears the in-flight
    /// mark.
    pub fn execute(&self, candidate: &Candidate, now_ms: i64, report: &mut TickReport) {
        let result = self.claim_and_run(candidate, now_ms);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.inflight.get(&candidate.name) == Some(&candidate.slot) {
            state.inflight.remove(&candidate.name);
        }
        drop(state);
        match result {
            Outcome::Ran => report.ran.push((candidate.name.clone(), candidate.slot)),
            Outcome::Lost => report.lost.push((candidate.name.clone(), candidate.slot)),
            Outcome::Gone => {}
            Outcome::Failed(reason) => report.failed.push((candidate.name.clone(), reason)),
        }
    }

    /// Clears the in-flight mark of a candidate that was never executed (a
    /// full queue refused it), so its slot can be listed again.
    pub fn release(&self, candidate: &Candidate) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.inflight.get(&candidate.name) == Some(&candidate.slot) {
            state.inflight.remove(&candidate.name);
        }
    }

    fn claim_and_run(&self, c: &Candidate, now_ms: i64) -> Outcome {
        let ready = now_ms.saturating_sub(self.timing.wait_ms());
        let hint = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            // A monitor this node no longer holds is not claimed: winning the
            // slot would leave nobody to run it.
            if !state
                .owned
                .iter()
                .any(|m| m.tenant == c.tenant && m.id == c.id)
            {
                return Outcome::Gone;
            }
            state.claims.get(&c.name).copied()
        };
        // A backup reads the claim first: a blind swap that loses is a billed write.
        let claim = match self.registry.claim(
            &c.tenant,
            &c.id,
            c.slot,
            hint.map(|h| h.0).filter(|_| !c.waits),
        ) {
            Ok(claim) => claim,
            Err(e) => return Outcome::Failed(e.to_string()),
        };
        // The monitor as held now, and the state a claim moves.
        let (version, body, period_ms, is_cron) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state
                .claims
                .insert(c.name.clone(), (claim.generation, c.slot));
            let Some(m) = state
                .owned
                .iter_mut()
                .find(|m| m.tenant == c.tenant && m.id == c.id)
            else {
                return Outcome::Gone;
            };
            if let Some(cron) = &mut m.cron {
                // Matches that came and went while this node was away are not run.
                cron.next =
                    crate::ism_run::cron::next_after(&cron.expression, &cron.timezone, ready);
            }
            (m.version, m.body.clone(), m.period_ms, m.cron.is_some())
        };
        if !claim.won {
            return Outcome::Lost;
        }
        let end = if is_cron {
            c.cron_end
        } else {
            i64::try_from(c.slot)
                .ok()
                .and_then(|s| s.checked_add(1))
                .and_then(|s| s.checked_mul(period_ms))
                .unwrap_or(now_ms)
        };
        match self
            .service
            .run_scheduled(&c.tenant, &c.id, version, &body, end)
        {
            Ok(()) => Outcome::Ran,
            Err(e) => Outcome::Failed(
                e.as_exception()
                    .map_or_else(String::new, |x| x.reason().to_owned()),
            ),
        }
    }

    fn refresh(&self, state: &mut State, now_ms: i64, live: &[&str]) -> Result<(), MetaError> {
        state.refreshed_at = Some(now_ms);
        // ALLOC: one id a live node, once a refresh.
        state.live = live.iter().map(|n| (*n).to_owned()).collect();
        // A deployment that never registered a monitor costs this one read.
        if !self.registry.in_use()? {
            state.owned.clear();
            return Ok(());
        }
        let tenants = state.cache.plan_with(&self.registry, &|shard| {
            self.placement.reads(&self.node, live, shard)
        })?;
        let mut held: HashMap<(String, String), Owned> = std::mem::take(&mut state.owned)
            .into_iter()
            .map(|o| ((o.tenant.clone(), o.id.clone()), o))
            .collect();
        // ALLOC: one body buffer a refresh, MAX_MONITOR_BYTES.
        let mut buf = vec![0u8; MAX_MONITOR_BYTES];
        let mut owned = Vec::new();
        let mut shard_rankings: HashMap<usize, Vec<&str>> = HashMap::new();
        for (tenant, changed, shard) in tenants {
            let monitors = Monitors::new(&self.store, &self.base, &tenant)?;
            let index = state.cache.index(&monitors, &tenant, changed)?;
            for (id, entry) in index.iter() {
                let cron = cron_of(&entry.schedule);
                let Some(period) = period_ms(&entry.schedule)
                    .or_else(|| cron.as_ref().map(|_| 0))
                    .filter(|_| entry.enabled)
                else {
                    continue;
                };
                let ranking = if self.placement.per_shard() {
                    // ALLOC: one ranking a shard that holds a monitor, at most 256.
                    shard_rankings
                        .entry(shard)
                        .or_insert_with(|| self.placement.ranking("", shard, live))
                        .clone()
                } else {
                    // ALLOC: at most `claimers` ids, once a monitor a refresh.
                    self.placement
                        .ranking(&format!("{tenant}/{id}"), shard, live)
                };
                let Some(backup) = Placement::role_in(&self.node, &ranking) else {
                    continue;
                };
                let kept = held
                    .remove(&(tenant.clone(), id.to_owned()))
                    .filter(|o| o.content == entry.content);
                let next = match kept {
                    Some(mut o) => {
                        o.period_ms = period;
                        o.backup = backup;
                        o
                    }
                    None => {
                        let Some(n) = monitors.body_of(entry, &mut buf)? else {
                            continue;
                        };
                        let Ok(body) =
                            serde_json::from_slice::<Value>(buf.get(..n).unwrap_or_default())
                        else {
                            continue;
                        };
                        Owned {
                            tenant: tenant.clone(),
                            id: id.to_owned(),
                            content: entry.content.clone(),
                            version: entry.version,
                            period_ms: period,
                            backup,
                            cron: cron.map(|(expression, timezone)| {
                                let next = crate::ism_run::cron::next_after(
                                    &expression,
                                    &timezone,
                                    now_ms.saturating_sub(self.timing.wait_ms()),
                                );
                                Cron {
                                    expression,
                                    timezone,
                                    next,
                                }
                            }),
                            body,
                        }
                    }
                };
                owned.push(Owned {
                    version: entry.version,
                    ..next
                });
            }
        }
        state.owned = owned;
        Ok(())
    }
}
