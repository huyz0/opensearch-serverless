//! Opening an epoch (docs/specs/ebs-quorum-writer W4, W5): the register's
//! rules, the peers, their incarnations, and one register write.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_cluster::log_ensemble::{EnsembleError, Ensembles};
use oss_format::{EnsembleFragment, EnsembleReplica, EnsembleState};

use super::stats::bump;
use super::{Epoch, Live, OpenRefusal, QuorumLog, pick, workers};

/// The longest wait between refused opens.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// The most incarnation calls one open makes.
const MAX_ASKS: usize = 8;
/// How long a peer that refused an incarnation call is passed over.
const REFUSED_FOR: Duration = Duration::from_secs(60);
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
        if live.next_open.is_some_and(|at| Instant::now() < at) {
            return Err(OpenRefusal::Backoff);
        }
        let opened = self.open_locked(&mut live);
        match &opened {
            Ok(_) => {
                live.next_open = None;
                live.backoff = Duration::ZERO;
            }
            Err(refusal) => {
                let counter = match refusal {
                    OpenRefusal::NotReady => &self.counters.refused_not_ready,
                    OpenRefusal::PreviousOpen(_) => &self.counters.refused_previous,
                    OpenRefusal::NoZone | OpenRefusal::TooFewZones => &self.counters.refused_zones,
                    OpenRefusal::Terminal(_) => &self.counters.refused_terminal,
                    _ => &self.counters.refused_register,
                };
                bump(counter);
                let first = self.config().open_backoff.min(MAX_BACKOFF);
                live.backoff = live.backoff.saturating_mul(2).clamp(first, MAX_BACKOFF);
                live.next_open = Instant::now().checked_add(live.backoff);
            }
        }
        opened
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
        let mut read = match live.register.take() {
            Some(read) => read,
            None => ensembles
                .read()
                // ALLOC: one error message, on a refusal only.
                .map_err(|e| OpenRefusal::Register(e.to_string()))?,
        };
        // An open epoch is this process's unseen attempt (never written:
        // closed empty) or a previous process's (only a takeover closes it).
        let open: Vec<(u64, [u8; 16])> = read
            .ensemble
            .epochs
            .iter()
            .filter(|e| e.state == EnsembleState::Open)
            .map(|e| (e.epoch, e.opener))
            // ALLOC: bounded by the fragment or the live candidates.
            .collect();
        for (epoch, opener) in open {
            if !live.unseen.contains(&opener) {
                live.register = Some(read);
                return Err(OpenRefusal::PreviousOpen(epoch));
            }
            read = match ensembles.close(&read, epoch, &opener, None) {
                Ok(closed) => closed,
                Err(e) => return Err(self.register_failed(live, e, None)),
            };
            live.unseen.retain(|n| n != &opener);
        }
        let Some(zone) = self.peers.own_zone() else {
            live.register = Some(read);
            return Err(OpenRefusal::NoZone);
        };
        let peers = self.choose(live, &zone);
        let [Some(p1), Some(p2)] = peers else {
            live.register = Some(read);
            return Err(OpenRefusal::TooFewZones);
        };
        let replicas = [(self.node.clone(), own.incarnation()), p1, p2];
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
        let opened = match ensembles.open(&read, nonce, fragment) {
            Ok(opened) => opened,
            Err(e) => return Err(self.register_failed(live, e, Some(nonce))),
        };
        let Some(epoch) = opened.opened_by(&nonce).map(|e| e.epoch) else {
            live.register = None;
            return Err(OpenRefusal::Register("opened epoch not found".into()));
        };
        live.register = Some(opened);
        self.workers.reset();
        live.epoch = Some(Epoch {
            epoch,
            own,
            replicas,
            next: 0,
            unknown: 0,
        });
        bump(&self.counters.epochs_opened);
        Ok(epoch)
    }

    /// Keeps what a failed register write leaves known.
    fn register_failed(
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
            .retain(|(_, at)| now.saturating_duration_since(*at) < REFUSED_FOR);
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
        chosen
    }
}

const _: () = assert!(workers::SLOTS == 3);
