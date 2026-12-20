//! Opening an epoch (docs/specs/ebs-quorum-writer W4, W5): the register's
//! rules, the peers, their incarnations, and one register write.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::{EnsembleError, Ensembles};
use oss_format::{EnsembleFragment, EnsembleReplica};

use super::stats::bump;
use super::{Epoch, Live, OpenRefusal, QuorumLog, pick, retire, workers};

/// The longest wait between refused opens.
pub(super) const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The most incarnation calls one open makes.
pub(super) const MAX_ASKS: usize = 8;
/// The most unseen open nonces remembered.
const MAX_UNSEEN: usize = 16;

impl QuorumLog {
    /// The epoch being written, opening one first if there is none.
    ///
    /// # Errors
    ///
    /// [`OpenRefusal`]: the epoch did not open and nothing may be appended.
    pub fn open_epoch(&self) -> Result<u64, OpenRefusal> {
        let mut live = self.live();
        if let Some(why) = &live.terminal {
            bump(&self.counters.refused_terminal);
            return Err(OpenRefusal::Terminal(why.clone()));
        }
        if let Some(epoch) = &live.epoch {
            return Ok(epoch.epoch);
        }
        if live.retiring {
            bump(&self.counters.refused_terminal);
            // ALLOC: one short message, on a refusal only.
            return Err(OpenRefusal::Terminal(retire::RETIRING.to_owned()));
        }
        if live.next_open.is_some_and(|at| Instant::now() < at) {
            return Err(OpenRefusal::Backoff);
        }
        let opened = self.open_locked(&mut live);
        match &opened {
            // The backoff itself is cleared by the epoch's first landed
            // append, so epochs that end unwritten open ever more slowly.
            Ok(_) => live.next_open = None,
            Err(refusal) => {
                let counter = match refusal {
                    OpenRefusal::NotReady => &self.counters.refused_not_ready,
                    OpenRefusal::NotClosed { .. } => &self.counters.refused_previous,
                    OpenRefusal::NoZone | OpenRefusal::TooFewZones => &self.counters.refused_zones,
                    OpenRefusal::Terminal(_) => &self.counters.refused_terminal,
                    _ => &self.counters.refused_register,
                };
                bump(counter);
                let zones = matches!(refusal, OpenRefusal::NoZone | OpenRefusal::TooFewZones);
                self.back_off(&mut live, zones);
            }
        }
        opened
    }

    /// Doubles the wait before the next open, from the configured first
    /// wait up to [`MAX_BACKOFF`]; after a refusal for too few zones
    /// (`zones`) up to the time a refusing peer is passed over, so a peer
    /// that starts answering is asked again soon after: such an open makes
    /// one register read and at most [`MAX_ASKS`] calls, no write.
    pub(super) fn back_off(&self, live: &mut Live, zones: bool) {
        let config = self.config();
        let first = config.open_backoff.min(MAX_BACKOFF);
        let most = if zones {
            config.peer_refused_for.clamp(first, MAX_BACKOFF)
        } else {
            MAX_BACKOFF
        };
        live.backoff = live.backoff.saturating_mul(2).clamp(first, most);
        live.next_open = Instant::now().checked_add(live.backoff);
    }

    fn open_locked(&self, live: &mut Live) -> Result<u64, OpenRefusal> {
        if !self.workers.running() {
            return Err(OpenRefusal::NoThreads);
        }
        let Some(own) = self.own.replica() else {
            return Err(OpenRefusal::NotReady);
        };
        let ensembles = Ensembles::new(self.state.as_ref(), &self.base, &self.node)
            // ALLOC: one error message, on a refusal only.
            .map_err(|e| OpenRefusal::Register(e.to_string()))?;
        let read = match live.register.take() {
            Some(read) => read,
            None => ensembles
                .read()
                // ALLOC: one error message, on a refusal only.
                .map_err(|e| OpenRefusal::Register(e.to_string()))?,
        };
        let read = self.close_earlier(live, &ensembles, read)?;
        let Some(zone) = self.peers.own_zone() else {
            live.register = Some(read);
            return Err(OpenRefusal::NoZone);
        };
        // A roll chose the peers already, with their incarnations; the set
        // is kept until an open succeeds, and used while it is fresh and
        // its peers are still live candidates.
        let replicas = match self.prepared(live) {
            Some([_, p1, p2]) => [(self.node.clone(), own.incarnation()), p1, p2],
            None => {
                let peers = self.choose(live, &zone);
                let [Some(p1), Some(p2)] = peers else {
                    live.register = Some(read);
                    return Err(OpenRefusal::TooFewZones);
                };
                [(self.node.clone(), own.incarnation()), p1, p2]
            }
        };
        let mut nonce = [0u8; 16];
        if getrandom::fill(&mut nonce).is_err() {
            live.register = Some(read);
            return Err(OpenRefusal::Register("no random nonce".into()));
        }
        let fragment = EnsembleFragment {
            first: 0,
            replicas: replicas
                .iter()
                .map(|(node, incarnation)| EnsembleReplica {
                    node_id: node.clone(),
                    incarnation: *incarnation,
                })
                // ALLOC: bounded by the fragment or the live candidates.
                .collect(),
        };
        let forget = super::forget::forgettable(live, &read);
        let opened = match ensembles.open_forgetting(&read, nonce, fragment, &forget) {
            Ok(opened) => opened,
            Err(e) => return Err(self.register_failed(live, e, Some(nonce))),
        };
        live.written_at = Some(Instant::now());
        self.counted(
            forget
                .iter()
                .filter(|(n, _)| opened.epoch(*n).is_none())
                .count(),
        );
        let Some(epoch) = opened.opened_by(&nonce).map(|e| e.epoch) else {
            live.register = None;
            return Err(OpenRefusal::Register("opened epoch not found".into()));
        };
        let held = u64::try_from(opened.ensemble.epochs.len()).unwrap_or(u64::MAX);
        self.counters.epochs_held.store(held, Ordering::Relaxed);
        // ALLOC: one nonce an epoch the register holds, at most its bound.
        live.mine.push(nonce);
        super::forget::settle(live, opened);
        live.first_opened.get_or_insert(epoch);
        live.prepared = None;
        // A return to three zones waits a full roll_after from each open,
        // so a reopen still degraded is not asked to return every upkeep.
        live.zones_back_since = None;
        self.workers.reset();
        live.epoch = Some(Epoch {
            epoch,
            own: std::sync::Arc::downgrade(&own),
            replicas,
            next: 0,
            unknown: 0,
            opened_at: Instant::now(),
            behind: [None; workers::SLOTS],
            missing: [None; workers::SLOTS],
        });
        bump(&self.counters.epochs_opened);
        let degraded = self.same_zone_peers(&replicas_of(live));
        if degraded {
            bump(&self.counters.degraded_opens);
        }
        self.counters.degraded.store(degraded, Ordering::Relaxed);
        Ok(epoch)
    }

    /// Keeps what a failed register write leaves known.
    pub(super) fn register_failed(
        &self,
        live: &mut Live,
        error: EnsembleError,
        nonce: Option<[u8; 16]>,
    ) -> OpenRefusal {
        // ALLOC: one error message, on a refusal only.
        let why = error.to_string();
        let unseen = |live: &mut Live| {
            if let Some(nonce) = nonce {
                if live.unseen.len() >= MAX_UNSEEN {
                    live.unseen.remove(0);
                }
                live.unseen.push(nonce);
            }
        };
        match error {
            EnsembleError::Conflict(now) => live.register = Some(now),
            EnsembleError::NotSeen(now) => {
                unseen(live);
                live.register = Some(now);
            }
            EnsembleError::Store(_) => {
                unseen(live);
                live.register = None;
            }
            EnsembleError::Full | EnsembleError::Exhausted => {
                live.terminal = Some(why.clone());
                self.counters.terminal.store(true, Ordering::Relaxed);
                return OpenRefusal::Terminal(why);
            }
            EnsembleError::NoSuchEpoch | EnsembleError::ReusedNonce | EnsembleError::Corrupt(_) => {
                live.register = None
            }
        }
        OpenRefusal::Register(why)
    }

    /// One peer in each of the two best other zones that answers with its
    /// incarnation, asking at most [`MAX_ASKS`].
    fn choose(&self, live: &mut Live, zone: &str) -> [Option<(String, [u8; 16])>; 2] {
        let now = Instant::now();
        live.refused
            .retain(|(_, at)| now.saturating_duration_since(*at) < self.config().peer_refused_for);
        let candidates = self.peers.candidates();
        let ranked = pick::rank(&self.node, zone, &candidates);
        let mut chosen: [Option<(String, [u8; 16])>; 2] = [None, None];
        let mut asks = 0usize;
        let mut filled = 0usize;
        'zones: for zone in ranked {
            for candidate in zone {
                if live.refused.iter().any(|(n, _)| n == &candidate.node_id) {
                    continue;
                }
                if asks >= MAX_ASKS {
                    break 'zones;
                }
                asks = asks.saturating_add(1);
                match self.link.incarnation(&candidate.node_id) {
                    Ok(incarnation) => {
                        if let Some(slot) = chosen.get_mut(filled) {
                            *slot = Some((candidate.node_id.clone(), incarnation));
                        }
                        filled = filled.saturating_add(1);
                        if filled >= chosen.len() {
                            break 'zones;
                        }
                        continue 'zones;
                    }
                    Err(_) => live.refused.push((candidate.node_id.clone(), now)),
                }
            }
        }
        if filled == 1 && self.config().degraded_zones {
            self.choose_same_zone(live, &candidates, &mut chosen, asks);
        }
        chosen
    }

    /// With one other zone answering, a second peer in that zone, the
    /// next by rank that answers (docs/specs/ebs-zone-loss-writes Z1): the
    /// own copy is in every ack, so every acked entry is still in two
    /// zones.
    fn choose_same_zone(
        &self,
        live: &mut Live,
        candidates: &[pick::Candidate],
        chosen: &mut [Option<(String, [u8; 16])>; 2],
        mut asks: usize,
    ) {
        let Some((first, _)) = chosen[0].clone() else {
            return;
        };
        let Some(zone) = candidates
            .iter()
            .find(|c| c.node_id == first)
            .map(|c| c.zone.clone())
        else {
            return;
        };
        let now = Instant::now();
        let ranked = pick::rank(&self.node, "", candidates);
        for candidate in ranked.iter().flatten() {
            if candidate.zone != zone
                || candidate.node_id == first
                || live.refused.iter().any(|(n, _)| n == &candidate.node_id)
            {
                continue;
            }
            if asks >= MAX_ASKS {
                return;
            }
            asks = asks.saturating_add(1);
            match self.link.incarnation(&candidate.node_id) {
                Ok(incarnation) => {
                    chosen[1] = Some((candidate.node_id.clone(), incarnation));
                    return;
                }
                Err(_) => live.refused.push((candidate.node_id.clone(), now)),
            }
        }
    }

    /// Whether `replicas`' two peers share a zone, by the live candidates.
    pub(super) fn same_zone_peers(&self, replicas: &[(String, [u8; 16])]) -> bool {
        let candidates = self.peers.candidates();
        let zone = |i: usize| {
            replicas
                .get(i)
                .and_then(|(n, _)| candidates.iter().find(|c| c.node_id == *n))
                .map(|c| c.zone.clone())
        };
        matches!((zone(1), zone(2)), (Some(a), Some(b)) if a == b)
    }
}

const _: () = assert!(workers::SLOTS == 3);

/// The replicas of the epoch being written, none without one.
fn replicas_of(live: &Live) -> Vec<(String, [u8; 16])> {
    // ALLOC: three node ids, once an open.
    live.epoch
        .as_ref()
        .map(|e| e.replicas.to_vec())
        .unwrap_or_default()
}

/// Keeps the nonces `read` still holds an epoch of: what deposing compares
/// against is the register, so nothing else needs remembering.
pub(super) fn keep_held(
    nonces: &mut Vec<[u8; 16]>,
    read: &oss_cluster::log_ensemble::EnsembleRead,
) {
    nonces.retain(|n| read.opened_by(n).is_some());
}
