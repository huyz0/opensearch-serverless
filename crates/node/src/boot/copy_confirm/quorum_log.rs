//! The quorum log replica's actions and lane (docs/specs/ebs-quorum-log,
//! part 1b): always registered; with
//! `serverless.wal.node_log.quorum.replica.enabled` on and a local copy
//! directory, answered on a lane of their own once the journal in
//! `<local copy dir>/quorum-log/` opens, else `Off`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::FsStore;
use oss_mem::MemoryBudget;
use oss_quorum_log::{FsDisk, Limits, OpenError, QuorumReplica};
use oss_transport::actions::quorum_log::ACTIONS;
use oss_transport::server::{Lane, ServerConfig};

use crate::boot::BootError;
use crate::boot::config::NodeConfig;
use crate::boot::renew::Renewal;
use crate::quorum_replica::{
    OpenRetry, OwnUpkeep, ReplicaHandler, ReplicaSlot, StoreRegisters, TICK, Upkeep, start_open,
};

/// The directory the journal lives in, under the local copy directory.
pub(crate) const DIR: &str = "quorum-log";

/// Registers the actions over a slot: `Starting` and opening on a thread of
/// its own when the node runs a replica, else `Off`.
pub(crate) fn register(
    registry: &mut crate::handlers::Registry,
    config: &NodeConfig,
    budget: &MemoryBudget,
    counts: Arc<oss_quorum_log::DiskCounts>,
) -> Result<Arc<ReplicaSlot>, BootError> {
    let run = config.quorum_log.zip(config.local_copy.as_ref());
    let slot = match run {
        Some(_) => ReplicaSlot::opening(),
        None => ReplicaSlot::off(),
    };
    let handler = ReplicaHandler::new(Arc::clone(&slot), budget.clone());
    for action in ACTIONS {
        registry
            .add(action, handler.clone())
            .map_err(|e| BootError::Cluster(e.to_string()))?;
    }
    if let Some((quorum, copies)) = run {
        let dir = copies.dir.join(DIR);
        warn_unless_fits(&copies.dir, copies.bytes, quorum.max_bytes);
        let limits = Limits {
            journal_bytes: quorum.max_bytes,
        };
        start_open(
            Arc::clone(&slot),
            Box::new(move || open(&dir, limits, &counts)),
            OpenRetry::default(),
        )
        .map_err(|e| BootError::Cluster(format!("the quorum log opener: {e}")))?;
    }
    Ok(slot)
}

fn open(
    dir: &Path,
    limits: Limits,
    counts: &Arc<oss_quorum_log::DiskCounts>,
) -> Result<QuorumReplica, OpenError> {
    let disk = FsDisk::new(dir).map_err(OpenError::Io)?;
    let counted = oss_quorum_log::CountingDisk::new(Box::new(disk), Arc::clone(counts));
    QuorumReplica::open_with(Box::new(counted), limits)
}

/// Warns when the local copies and the journal together may outgrow the
/// filesystem: the copies shed under the disk watermarks, the journal
/// answers `Full` at its own cap.
fn warn_unless_fits(dir: &Path, copies: u64, journal: u64) {
    let total = FsStore::new(dir)
        .ok()
        .and_then(|s| s.space())
        .map(|s| s.total);
    if let Some(warning) = fit_warning(total, copies, journal) {
        oss_obs::warn!(
            "the local copies and the quorum log journal may outgrow the filesystem",
            warning = &warning
        );
    }
}

/// The warning [`warn_unless_fits`] gives for a filesystem of `total` bytes.
fn fit_warning(total: Option<u64>, copies: u64, journal: u64) -> Option<String> {
    let total = total.filter(|t| copies.saturating_add(journal) > *t)?;
    // ALLOC: one line, at start.
    Some(format!(
        "OSS_LOCAL_COPY_BYTES [{copies}] and serverless.wal.node_log.quorum.replica.max_bytes [{journal}] together exceed the filesystem's {total} bytes"
    ))
}

/// A guard that closes the replica when the node stops, so a node started
/// again in this process opens the journal: `None` for a node with none.
pub(crate) fn closer(slot: &Arc<ReplicaSlot>) -> Result<Option<Renewal>, BootError> {
    if !slot.runs() {
        return Ok(None);
    }
    let slot = Arc::clone(slot);
    Renewal::spawn_closing(
        "quorum-log-close",
        Duration::from_secs(3600),
        || {},
        move || slot.close(),
    )
    .map(Some)
    .map_err(|e| BootError::Cluster(format!("the quorum log closer: {e}")))
}

/// The replica's upkeep thread (docs/specs/ebs-quorum-upkeep U1, U2),
/// with the node's quorum log upkeep when it writes one: `None` for a node
/// running no replica.
pub(crate) fn upkeep(
    slot: &Arc<ReplicaSlot>,
    (config, state): (&NodeConfig, &Arc<dyn oss_blob::StateStore>),
    committer: Option<Arc<oss_writer::log::NodeLogCommitter>>,
) -> Result<Option<Renewal>, BootError> {
    if !slot.runs() {
        return Ok(None);
    }
    let state = Arc::clone(state);
    let own = committer.map(|c| Box::new(move || c.quorum_upkeep()) as OwnUpkeep);
    let upkeep = Upkeep::new(
        Arc::clone(slot),
        Box::new(StoreRegisters::new(state, &config.base)),
        own,
    );
    Renewal::spawn_named("quorum-log-upkeep", TICK, move || {
        upkeep.tick(std::time::Instant::now());
    })
    .map(Some)
    .map_err(|e| BootError::Cluster(format!("the quorum log upkeep: {e}")))
}

/// `transport` with the replica's lane, when the node runs one.
pub(super) fn with_lane(config: &NodeConfig, mut transport: ServerConfig) -> ServerConfig {
    transport.lanes.extend(lane(config));
    transport
}

/// The replica's lane, when the node runs one.
pub(crate) fn lane(config: &NodeConfig) -> Option<Lane> {
    let quorum = config.quorum_log.filter(|_| config.local_copy.is_some())?;
    Some(Lane {
        // ALLOC: five action names, once a node.
        actions: ACTIONS.iter().map(|a| (*a).to_owned()).collect(),
        workers: quorum.workers,
        queue: quorum.queue,
        header: None,
    })
}

/// What a drain reads of other writers' quorum logs on a node that runs a
/// replica: it leaves them and waits for their epochs here to close
/// (docs/specs/ebs-drain-quorum). A node that keeps no local copies builds
/// no drain, so nothing leaves or waits: said once at start.
pub(super) fn quorum_held(
    slot: &Arc<ReplicaSlot>,
    state: &Arc<dyn oss_blob::StateStore>,
    (config, assembled): (&NodeConfig, &crate::assemble::Assembled),
) -> Option<Arc<dyn crate::ebs_drain::QuorumHeld>> {
    if !slot.runs() {
        return None;
    }
    if assembled.search.local_copies().is_none() {
        oss_obs::warn!(
            "ebs drain: this node runs a quorum log replica but keeps no local copies; a drain does not wait for other writers' epochs here"
        );
        return None;
    }
    // ALLOC: once a node.
    Some(Arc::new(crate::ebs_drain::ReplicaEpochs::over_store(
        Arc::clone(slot),
        Arc::clone(state),
        &config.base,
        &config.node_id,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(quorum: bool, copies: bool) -> NodeConfig {
        let lookup = |key: &str| {
            Some(
                match key {
                    "OSS_NODE_ID" => "n1",
                    "OSS_STORE" => "fs",
                    "OSS_FS_ROOT" => "/tmp/unused",
                    "OSS_LOCAL_COPY_DIR" if copies => "/tmp/unused-copies",
                    "OSS_LOCAL_COPY_BYTES" => "1048576",
                    "serverless.wal.node_log.quorum.replica.enabled" if quorum => "true",
                    "serverless.wal.node_log.quorum.replica.workers" => "7",
                    "serverless.wal.node_log.quorum.replica.queue" => "9",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        NodeConfig::from_lookup(lookup).expect("valid")
    }

    struct Held(&'static [(&'static str, &'static str)]);

    impl oss_types::settings::Source for Held {
        fn value(&self, key: &str) -> Option<&str> {
            self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
        }
    }

    fn env(dir: bool) -> impl Fn(&str) -> Option<String> {
        move |key| {
            match key {
                "OSS_NODE_ID" => Some("n1"),
                "OSS_STORE" => Some("fs"),
                "OSS_FS_ROOT" => Some("/data"),
                "OSS_LOCAL_COPY_DIR" if dir => Some("/data/copies"),
                "OSS_LOCAL_COPY_BYTES" => Some("1048576"),
                // Never read: the replica's settings come from the register.
                "serverless.wal.node_log.quorum.replica.enabled" => Some("true"),
                _ => None,
            }
            .map(str::to_owned)
        }
    }

    // docs/specs/ebs-quorum-log AC-11
    #[test]
    fn the_replica_settings_come_from_the_register_and_a_node_without_copies_is_warned() {
        use crate::boot::persisted::{over, warnings};
        let off = Held(&[]);
        let c = NodeConfig::from_lookup(over(env(true), &off)).expect("valid");
        assert_eq!(c.quorum_log, None, "the environment cannot turn it on");
        let on = Held(&[
            ("serverless.wal.node_log.quorum.replica.enabled", "true"),
            ("serverless.wal.node_log.quorum.replica.workers", "3"),
            ("serverless.wal.node_log.quorum.replica.queue", "5"),
            (
                "serverless.wal.node_log.quorum.replica.max_bytes",
                "300000000",
            ),
        ]);
        let c = NodeConfig::from_lookup(over(env(true), &on)).expect("valid");
        let q = c.quorum_log.expect("runs");
        assert_eq!((q.workers, q.queue, q.max_bytes), (3, 5, 300_000_000));
        let defaults = Held(&[("serverless.wal.node_log.quorum.replica.enabled", "true")]);
        let c = NodeConfig::from_lookup(over(env(true), &defaults)).expect("valid");
        let q = c.quorum_log.expect("runs");
        assert_eq!((q.workers, q.queue, q.max_bytes), (16, 32, 64 << 30));
        assert!(
            !warnings(&env(true), &on)
                .iter()
                .any(|w| w.contains("quorum"))
        );
        let c = NodeConfig::from_lookup(over(env(false), &on)).expect("valid");
        assert_eq!(c.quorum_log, None, "no local copy directory");
        let warned = warnings(&env(false), &on);
        assert!(
            warned
                .iter()
                .any(|w| w.contains("keeps no quorum log replica")),
            "{warned:?}"
        );
    }

    #[test]
    fn a_journal_cap_past_the_filesystem_beside_the_copies_is_named() {
        assert!(fit_warning(Some(100), 40, 61).is_some_and(|w| w.contains("exceed")));
        assert_eq!(fit_warning(Some(100), 40, 60), None);
        assert_eq!(fit_warning(None, u64::MAX, u64::MAX), None);
    }

    // docs/specs/ebs-quorum-log AC-13
    #[test]
    fn the_replica_actions_get_a_lane_of_their_own_only_when_it_runs() {
        let base = || crate::boot::transport::server_config(&config(false, false), "e1", 4);
        let lanes = with_lane(&config(true, true), base()).lanes;
        let lane = lanes
            .iter()
            .find(|l| l.actions.iter().any(|a| a == ACTIONS[1]))
            .expect("a quorum log lane");
        assert_eq!(lane.actions, ACTIONS.map(str::to_owned).to_vec());
        assert_eq!((lane.workers, lane.queue), (7, 9));
        for (quorum, copies) in [(false, true), (true, false), (false, false)] {
            let lanes = with_lane(&config(quorum, copies), base()).lanes;
            assert!(
                lanes
                    .iter()
                    .all(|l| !l.actions.iter().any(|a| a == ACTIONS[1]))
            );
        }
    }
}
