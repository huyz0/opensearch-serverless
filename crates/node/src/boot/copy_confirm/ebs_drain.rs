//! The draining holder's evacuation, wired (docs/specs/ebs-drain): with
//! copy confirmations on, a drain request starts an evacuation of the
//! shards this node holds before it may stop, and the drain routes answer
//! its status. The evacuation is built once the holdings record is
//! reconciled; a drain asked earlier starts then.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::copies::CopyRule;
use oss_cluster::holdings::Holdings;
use oss_cluster::lease::Membership;
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use crate::boot::config::NodeConfig;
use crate::boot::config::copy_gate::DEADLINE_MILLIS;
use crate::boot::support::Held;
use crate::copy_confirm::Activity;
use crate::copy_gate::{CopyGates, GateConfig, Mode, TransportConfirmLink};
use crate::ebs_drain::{DrainCommits, DrainConfig, Evacuation, HoldingsRecord, Phase, Seams};
use crate::lifecycle::Evacuate;
use crate::local_copy::LocalCopies;
use crate::meta_registers::MetaRegisters;
use oss_format::DrainPhase;

/// Shards one walk asks about at once until the register is read.
pub(in crate::boot) const SHARDS: usize = crate::copy_tuning::DEFAULT_OUTGOING;

/// Where a node's drain stands before its evacuation is built.
enum Stage {
    /// The holdings record is not reconciled yet.
    Starting,
    /// Another process owns the record: this one holds nothing it may
    /// evacuate.
    NotOwner,
    /// Built.
    Ready(Arc<Evacuation>),
    /// The node stopped: no evacuation starts any more.
    Stopped,
}

/// The node's drain: the evacuation once built, and whether a drain was
/// asked before.
pub(in crate::boot) struct NodeDrain {
    stage: Mutex<(Stage, bool)>,
}

impl NodeDrain {
    /// A drain whose evacuation is not built yet.
    pub(in crate::boot) fn new() -> Arc<Self> {
        // ALLOC: once a node.
        Arc::new(Self {
            stage: Mutex::new((Stage::Starting, false)),
        })
    }

    /// Installs `evacuation`, starting it when a drain was asked already.
    /// After the node stopped, nothing starts.
    pub(in crate::boot) fn install(&self, evacuation: Arc<Evacuation>) {
        let asked = {
            let mut stage = self.lock();
            if matches!(stage.0, Stage::Stopped) {
                return;
            }
            stage.0 = Stage::Ready(Arc::clone(&evacuation));
            stage.1
        };
        if asked {
            begin(&evacuation);
        }
    }

    /// Notes that this process never evacuates: another owns the record,
    /// and it confirms nothing, so nothing counts a copy of its.
    pub(in crate::boot) fn not_owner(&self) {
        let mut stage = self.lock();
        if !matches!(stage.0, Stage::Stopped) {
            stage.0 = Stage::NotOwner;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Stage, bool)> {
        self.stage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The evacuation once built, and whether a drain was asked; `None`
    /// while starting, `Some(None)` when not the owner.
    fn ready(&self) -> (Option<Option<Arc<Evacuation>>>, bool) {
        let stage = self.lock();
        let built = match &stage.0 {
            Stage::Starting => None,
            Stage::NotOwner | Stage::Stopped => Some(None),
            Stage::Ready(evacuation) => Some(Some(Arc::clone(evacuation))),
        };
        (built, stage.1)
    }
}

/// Starts `evacuation`'s thread (once; a failed start is tried again at
/// the next status or drain request).
fn begin(evacuation: &Arc<Evacuation>) {
    if let Err(e) = evacuation.start() {
        oss_obs::warn!(
            "ebs drain: the drain thread did not start, tried again next request",
            why = &e.to_string()
        );
    }
}

impl Evacuate for NodeDrain {
    fn start(&self) {
        let evacuation = {
            let mut stage = self.lock();
            stage.1 = true;
            match &stage.0 {
                Stage::Ready(evacuation) => Some(Arc::clone(evacuation)),
                Stage::Starting | Stage::NotOwner | Stage::Stopped => None,
            }
        };
        if let Some(evacuation) = evacuation {
            begin(&evacuation);
        }
    }

    fn lease_phase(&self) -> Option<DrainPhase> {
        let evacuation = {
            let stage = self.lock();
            if !stage.1 {
                return None;
            }
            match &stage.0 {
                Stage::Starting => return Some(DrainPhase::Evacuating),
                // Holds nothing a writer counts.
                Stage::NotOwner => return Some(DrainPhase::Drained),
                Stage::Stopped => return None,
                Stage::Ready(evacuation) => Arc::clone(evacuation),
            }
        };
        Some(if evacuation.status().phase == Phase::Drained {
            DrainPhase::Drained
        } else {
            DrainPhase::Evacuating
        })
    }

    fn stop(&self) {
        let was = std::mem::replace(&mut self.lock().0, Stage::Stopped);
        if let Stage::Ready(evacuation) = was {
            evacuation.stop();
        }
    }

    fn status(&self, settled: bool) -> String {
        if matches!(self.lock().0, Stage::Stopped) {
            return r#"{"drained":false,"evacuates":true,"phase":"stopped"}"#.to_owned();
        }
        match self.ready() {
            (Some(Some(evacuation)), asked) => {
                if asked {
                    begin(&evacuation);
                }
                evacuation.status().to_json(settled)
            }
            (None, _) => r#"{"drained":false,"evacuates":true,"phase":"starting"}"#.to_owned(),
            // ALLOC: one short status body a request.
            (Some(None), asked) => format!(
                r#"{{"drained":{},"evacuates":true,"phase":"not_owner"}}"#,
                asked && settled
            ),
        }
    }
}

/// What the evacuation is built from, gathered at wire time.
pub(in crate::boot) struct Parts {
    pub(in crate::boot) gates: Arc<CopyGates>,
    pub(in crate::boot) commits: DrainCommits,
    pub(in crate::boot) budget: Duration,
    pub(in crate::boot) regional: bool,
}

/// The drain's own gates and its reads of the held shards' indices. Each
/// caller gets gates of its own: never share one between a drain and a
/// repair, whose gates ask their own node as a holder (`ask_self`).
///
/// # Errors
///
/// The descriptor store cannot be built over `store`.
pub(in crate::boot) fn parts(
    config: &NodeConfig,
    (registers, store): (&MetaRegisters, &Arc<dyn BlobStore>),
    membership: &Arc<Membership>,
    (client, auth): (&Arc<Client>, &Arc<Authenticator>),
) -> Result<Parts, String> {
    let (rule, budget) = config.publish_after_copies.map_or(
        (CopyRule::default(), Duration::from_millis(DEADLINE_MILLIS)),
        |gate| (gate.rule, Duration::from_millis(gate.deadline_millis)),
    );
    // Its own gates, never the publisher's: a drain's asks take no
    // publisher slots and its cooldowns stay its own.
    let gates = CopyGates::new(
        &config.node_id,
        &config.base,
        // ALLOC: once a node.
        Arc::new(Held(Arc::clone(membership))),
        Arc::new(TransportConfirmLink::new(
            Arc::clone(client),
            Arc::clone(auth),
        )),
        GateConfig {
            mode: Mode::Enforce,
            rule,
            deadline: budget,
            rate: crate::copy_tuning::DEFAULT_RECOVERY,
            spare: 0,
        },
    );
    let descriptors = registers
        .descriptors(
            Arc::clone(store),
            &config.base,
            oss_meta::DeleteMode::Tombstone,
        )
        .map_err(|e| format!("the drain's descriptor store: {e}"))?;
    Ok(Parts {
        gates,
        commits: DrainCommits::new(descriptors, &config.base),
        budget,
        regional: config.object_store_keeps_commits(),
    })
}

/// Reads of the held shards' indices for the check of deleted indices at
/// a holder's start (docs/specs/ebs-repair-walk, W5).
///
/// # Errors
///
/// The descriptor store cannot be built over `store`.
pub(in crate::boot) fn deleted_check(
    config: &NodeConfig,
    (registers, store): (&MetaRegisters, &Arc<dyn BlobStore>),
) -> Result<DrainCommits, String> {
    let descriptors = registers
        .descriptors(
            Arc::clone(store),
            &config.base,
            oss_meta::DeleteMode::Tombstone,
        )
        .map_err(|e| format!("the deleted-index check's descriptor store: {e}"))?;
    Ok(DrainCommits::new(descriptors, &config.base))
}

/// Lets go of the held shards whose index is gone, unless a confirmation
/// of one is being answered or was answered since `looked`, and takes
/// the lines of every shard no longer held off `holdings`, deciding each
/// under the record's lock so a confirmation that adds its line meanwhile
/// keeps it: one descriptor read an index held. `looked` is taken before
/// the holder starts answering, so a confirmation answered before the
/// look-up ran still keeps its shard. Returns how many were let go.
pub(in crate::boot) fn release_deleted(
    commits: &DrainCommits,
    copies: &LocalCopies,
    holdings: &Arc<Holdings>,
    looked: std::time::Instant,
) -> usize {
    let released: Vec<String> = commits
        .looks(&copies.held_shards())
        .gone
        .into_iter()
        .filter(|shard| copies.release_untouched_since(shard, looked))
        // ALLOC: one name a shard let go, once a holder's start.
        .collect();
    if released.is_empty() {
        return 0;
    }
    // A name left in the record says only that this node may hold it; the
    // next prune takes it off.
    if let Err(e) = holdings.prune(&|shard| copies.holds(shard)) {
        oss_obs::warn!(
            "ebs: the holdings record keeps names it could drop",
            why = &e.to_string()
        );
    }
    oss_obs::info!(
        "ebs: let go of held shards of deleted indices",
        shards = released.len()
    );
    released.len()
}

/// Builds the evacuation over `copies`, the holder's `activity` and the
/// reconciled `holdings`, with the shards the node `writes` and the other
/// writers' `quorum` log epochs it keeps, installs it in `drain` and
/// returns it.
pub(in crate::boot) fn install(
    drain: &NodeDrain,
    parts: Parts,
    (copies, activity, holdings): (Arc<LocalCopies>, Arc<Activity>, Arc<Holdings>),
    live: Arc<oss_types::settings::Live>,
    (writes, quorum): (
        crate::ebs_drain::Writes,
        Option<Arc<dyn crate::ebs_drain::QuorumHeld>>,
    ),
) -> Arc<Evacuation> {
    // ALLOC: once a node.
    let commits = Arc::new(parts.commits);
    let gates = parts.gates;
    // Each index's own count, from the descriptor the drain's look read; a
    // drain never asks for fewer copies than when the node started, nor
    // fewer than it asked a shard's holders before (docs/specs/ebs-settings
    // AC-10).
    let counts = Arc::clone(&commits);
    gates.set_index_copies(Box::new(move |_, uuid| counts.copies_of(uuid)));
    gates.keep_floor();
    let evacuation = Evacuation::new(
        Seams {
            held: copies,
            quiet: activity,
            commits,
            record: Arc::new(HoldingsRecord(holdings)),
            gates: Arc::clone(&gates),
        },
        DrainConfig {
            shards: SHARDS,
            budget: parts.budget,
            // When the object store keeps every commit, it counts as one
            // copy in a zone of its own.
            regional: parts.regional,
        },
    );
    evacuation.set_writes(writes);
    if let Some(quorum) = quorum {
        evacuation.set_quorum(quorum);
    }
    // `node_concurrent_outgoing_recoveries`, as the node follows the
    // register, read at each walk.
    // The copy settings too, enforced whatever the publish gate's mode.
    evacuation.set_shards_source(Box::new(move || {
        let now = live.current();
        let mut config = gates.config().followed(&*now);
        config.mode = Mode::Enforce;
        gates.set_config(config);
        gates.set_shape(crate::copy_gate::Shape::read(&*now));
        crate::copy_tuning::Tuning::read(&*now).outgoing
    }));
    drain.install(Arc::clone(&evacuation));
    evacuation
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/ebs-drain AC-12
    #[test]
    fn before_its_evacuation_is_built_a_drain_answers_starting_or_not_owner() {
        let drain = NodeDrain::new();
        let starting = r#"{"drained":false,"evacuates":true,"phase":"starting"}"#;
        assert_eq!(drain.status(true), starting);
        drain.start();
        assert_eq!(drain.status(true), starting);
        drain.not_owner();
        assert_eq!(
            drain.status(false),
            r#"{"drained":false,"evacuates":true,"phase":"not_owner"}"#,
            "not settled yet"
        );
        assert_eq!(
            drain.status(true),
            r#"{"drained":true,"evacuates":true,"phase":"not_owner"}"#,
            "it holds nothing a writer counts: drained once settled"
        );
    }

    // docs/specs/ebs-drain AC-12
    #[test]
    fn a_drain_asked_before_its_evacuation_is_built_starts_once_installed() {
        let drain = NodeDrain::new();
        drain.start();
        let evacuation = crate::ebs_drain::tests::nothing_held();
        drain.install(Arc::clone(&evacuation));
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while !drain.status(true).contains(r#""drained":true"#) {
            assert!(std::time::Instant::now() < end, "{}", drain.status(true));
            std::thread::yield_now();
        }
        assert!(!evacuation.start().expect("no thread"), "already started");
        assert!(
            drain.status(false).contains(r#""drained":false"#),
            "not settled: not drained"
        );
    }

    // docs/specs/ebs-drain AC-12
    #[test]
    fn a_drain_not_asked_does_not_start_when_installed() {
        let drain = NodeDrain::new();
        drain.install(crate::ebs_drain::tests::nothing_held());
        std::thread::sleep(Duration::from_millis(50));
        assert!(drain.status(true).contains(r#""phase":"idle""#));
    }
    // docs/specs/ebs-open-items AC-3
    #[test]
    fn a_stopped_node_stops_its_running_drain_and_starts_none_later() {
        use crate::ebs_drain::Phase;
        use crate::ebs_drain::tests::waiting_on_the_thread;

        // Running, waiting between walks on the condvar: stopping wakes it
        // and it asks nothing more.
        let drain = NodeDrain::new();
        drain.start();
        let (evacuation, looks) = waiting_on_the_thread();
        drain.install(Arc::clone(&evacuation));
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while looks() == 0 {
            assert!(std::time::Instant::now() < end, "never looked");
            std::thread::yield_now();
        }
        drain.stop();
        let end = std::time::Instant::now() + Duration::from_millis(500);
        while evacuation.status().phase != Phase::Stopped {
            assert!(
                std::time::Instant::now() < end,
                "not woken: {:?}",
                evacuation.status()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let seen = looks();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(looks(), seen, "no look after the stop");
        assert!(drain.status(true).contains(r#""phase":"stopped""#));

        // Installed after the node stopped (the record reconciled late):
        // never started, even when a drain was asked.
        let drain = NodeDrain::new();
        drain.start();
        drain.stop();
        let late = crate::ebs_drain::tests::nothing_held();
        drain.install(Arc::clone(&late));
        drain.not_owner();
        assert!(
            late.start().expect("a thread"),
            "the install did not start it"
        );
        late.stop();
        assert!(drain.status(true).contains(r#""phase":"stopped""#));
        // Stopped between an install and its start (a stop racing a drain
        // request): no thread is spawned.
        let raced = crate::ebs_drain::tests::nothing_held();
        raced.stop();
        assert!(
            !raced.start().expect("no thread"),
            "a stopped drain never spawns"
        );
    }

    // docs/specs/ebs-open-items AC-2
    #[test]
    fn the_lease_phase_follows_the_drain_from_asked_to_drained() {
        let drain = NodeDrain::new();
        assert_eq!(drain.lease_phase(), None, "not asked");
        drain.start();
        assert_eq!(
            drain.lease_phase(),
            Some(DrainPhase::Evacuating),
            "starting"
        );
        let evacuation = crate::ebs_drain::tests::nothing_held();
        drain.install(Arc::clone(&evacuation));
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while evacuation.status().phase != Phase::Drained {
            assert!(std::time::Instant::now() < end, "{:?}", evacuation.status());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(drain.lease_phase(), Some(DrainPhase::Drained));
        drain.stop();
        assert_eq!(drain.lease_phase(), None, "stopped");
        let other = NodeDrain::new();
        other.start();
        other.not_owner();
        assert_eq!(
            other.lease_phase(),
            Some(DrainPhase::Drained),
            "holds nothing"
        );
    }
}
