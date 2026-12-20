//! A node follows the cluster register while it runs: the plugin switches,
//! the checkpoint age, the Painless limits, and with the tail overlay on,
//! refresh visibility.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, GetHedge};
use oss_types::settings::{Live, Source};

use super::renew::Renewal;
use super::{BootError, NodeConfig, tail::visibility as node_mode};
use crate::assemble::{Assembled, Config};
use crate::cluster_live::{ClusterFeed, visibility};
use crate::meta_hint::Generation;
use crate::tail_node::VisibilityHandle;
use crate::writer::{CheckpointAge, RefreshVisibility};

/// The thread that reads the cluster register, and what it changes.
pub(super) struct Following {
    handle: Option<VisibilityHandle>,
    live: Arc<Live>,
    reread: Arc<dyn Fn() + Send + Sync>,
    /// The generation of the register this node has put in force.
    generation: Generation,
    heartbeat: Arc<super::heartbeat::ping::ModeCell>,
    _thread: Renewal,
}

impl Following {
    /// Reads the register now, as a peer's change hint asks.
    pub(super) fn reread(&self) -> Arc<dyn Fn() + Send + Sync> {
        Arc::clone(&self.reread)
    }

    /// What gives the generation of the register this node has applied.
    pub(super) fn generation(&self) -> Generation {
        Arc::clone(&self.generation)
    }

    /// The cluster register's snapshot in force, which the poll replaces;
    /// the search service reads its dynamic settings from it.
    pub(super) fn live(&self) -> Arc<Live> {
        Arc::clone(&self.live)
    }

    /// The heartbeat mode the cluster settings name, which the poll updates.
    pub(super) fn heartbeat(&self) -> Arc<super::heartbeat::ping::ModeCell> {
        Arc::clone(&self.heartbeat)
    }

    /// The mode the writer is in, when the overlay is on.
    pub(super) fn mode(&self) -> Option<RefreshVisibility> {
        self.handle.as_ref().map(VisibilityHandle::writer_mode)
    }
}

/// Puts the settings a register snapshot names in force beside the plugin
/// switches: the checkpoint age commits are staged for, when they are, and
/// the Painless limits. A value out of bounds keeps the one in force.
fn apply(snapshot: &dyn Source, checkpoint: Option<&CheckpointAge>, get_hedge: &GetHedge) {
    if let Err(why) = get_hedge.apply(snapshot) {
        oss_obs::warn!(
            "cluster setting refused, the read hedging in force is kept",
            why = &why.to_string()
        );
    }
    if let Some(age) = checkpoint
        && let Err(why) = age.apply(snapshot)
    {
        oss_obs::warn!(
            "cluster setting refused, the checkpoint age in force is kept",
            why = &why.to_string()
        );
    }
    crate::painless_setting::apply_limits(snapshot);
    crate::usage_metrics::tracing_setting::apply(snapshot);
}

/// Reads the register once now, so the node starts in the mode the cluster
/// names, and then every `OSS_CLUSTER_SETTINGS_POLL_MS`: one GET a poll, and
/// one a peer's change hint. Each read that finds a newer register sets the
/// node's plugin switches, checkpoint age and Painless limits, and the
/// overlay's mode when the overlay is on.
pub(super) fn start(
    assembled: &Assembled,
    node: &Config,
    store: Arc<dyn BlobStore>,
    config: &NodeConfig,
    load: &Arc<crate::writer::LoadReport>,
) -> Result<Following, BootError> {
    let heartbeat = Arc::<super::heartbeat::ping::ModeCell>::default();
    let applying = Arc::clone(&heartbeat);
    let (handle, gates) = (assembled.tail_visibility(), node.live.clone());
    let checkpoint = assembled.role.checkpoint_age();
    // Installed after this starts: looked up at each read.
    let role = Arc::clone(&assembled.role);
    let copies = assembled.search.local_copies().map(Arc::clone);
    // Filled once the repair starts, after this.
    let repair = Arc::clone(&assembled.repair);
    let quorum = Arc::clone(&assembled.quorum_log);
    let held_warned = std::sync::atomic::AtomicBool::new(false);
    let poll = Duration::from_millis(config.meta.poll_millis);
    let (load, disk) = (Arc::clone(load), crate::disk_class::Watch::new(poll));
    let shedder = crate::disk_class::shed::Shedder::new(Instant::now(), poll);
    let get_hedge = Arc::clone(&assembled.get_hedge);
    let plugin_settings = Arc::clone(&assembled.plugin_settings);
    let events = assembled.events.clone();
    let feed = ClusterFeed::new(&node.registers, store, &config.base, Arc::new(Live::new()))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    let live = Arc::clone(feed.live());
    let node = node_mode(config.refresh_visibility);
    let applied = Arc::clone(&live);
    let generation: Generation = Arc::new(move || applied.current().generation);
    let tick: Arc<dyn Fn() + Send + Sync> = {
        let handle = handle.clone();
        Arc::new(move || {
            let read = feed.read();
            if let Ok(true) = read {
                let held = feed.live().current();
                gates.apply(&*held);
                apply(&*held, checkpoint.as_ref(), &get_hedge);
                if let Some(handle) = &handle {
                    handle.set(visibility(&*held, node));
                }
            }
            // Every read, newer or not, and no request: gates installed after
            // the first read still take what the register says.
            let now = feed.live().current();
            // The heartbeat follows every read that answered, the first read of
            // a register never written included: its default is `verdict`,
            // and a node that has read nothing stays off.
            if read.is_ok() {
                applying.apply(&*now);
            }
            // Peers pick this node only while its replica answers: open, and
            // its journal not broken by a failed write.
            load.set_quorum(
                quorum
                    .get()
                    .and_then(|s| s.replica())
                    .is_some_and(|r| !r.stats().broken),
            );
            // Every read: a register never written leaves the first read
            // not newer, and the hold would stay off (0) instead of taking
            // its default window.
            if let Err(why) = role.apply_hold(&*now)
                && matches!(read, Ok(true))
            {
                oss_obs::warn!(
                    "cluster setting refused, the write hold in force is kept",
                    why = &why.to_string()
                );
            }
            role.set_quorum_log_config(crate::quorum_log_setting::writer_config(&*now));
            role.set_unpublished_bound(crate::quorum_log_setting::unpublished_bound(&*now));
            role.set_unpublished_bytes(crate::quorum_log_setting::unpublished_bytes(&*now));
            role.set_publish_on_roll(crate::quorum_log_setting::publish_on_roll(&*now));
            #[cfg(feature = "writer")]
            crate::forward::lapse::apply(&*now);
            // The lease says so while the open epoch's peers share a zone
            // (docs/specs/ebs-health D3).
            load.ebs()
                .set_degraded(role.quorum_log_stats().is_some_and(|s| s.degraded));
            if let Some(stats) = role.quorum_log_stats()
                && let Some(warning) =
                    crate::quorum_log_setting::epochs_held_warning(stats.epochs_held, &held_warned)
            {
                oss_obs::warn!("quorum log replica holds many epochs", warning = &warning);
            }
            if let Some(gates) = role.copy_gates() {
                gates.set_config(gates.config().followed(&*now));
                gates.set_shape(crate::copy_gate::Shape::read(&*now));
            }
            if let Some(copies) = &copies {
                let tuning = crate::copy_tuning::Tuning::read(&*now);
                copies.set_rates(tuning.recovery, tuning.replication);
                // The lease says the class at its next renewal.
                let marks = crate::disk_class::Marks::read(&*now);
                copies.set_marks(marks);
                load.set_disk(disk.observe(copies.disk_use(), marks, Instant::now()));
                load.ebs().set_held(copies.on_disks_indices());
                let idle = crate::disk_class::shed::idle_after(&*now);
                shedder.tick(&**copies, marks, idle, Instant::now());
            }
            if let Some(repair) = repair.get() {
                let (lost, waiting) = repair.ebs_lines();
                load.ebs().set_walk(lost, waiting);
            }
            // Each plugin is told its settings once, and again when they change.
            plugin_settings.deliver(&*feed.live().current(), &events, crate::clock::now_millis());
        })
    };
    tick();
    let thread = Renewal::spawn_named(
        "cluster-settings",
        Duration::from_millis(config.meta.poll_millis),
        {
            let tick = Arc::clone(&tick);
            move || tick()
        },
    )
    .map_err(|e| BootError::Cluster(format!("cluster settings thread: {e}")))?;
    Ok(Following {
        handle,
        live,
        reread: tick,
        generation,
        heartbeat,
        _thread: thread,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn a_register_snapshot_steers_the_read_hedge_and_a_bad_value_keeps_the_old_one() {
        let hedge = GetHedge::new();
        let snap = |on: &str, after: &str| {
            BTreeMap::from([
                (
                    "serverless.store.get_hedge.enabled".to_owned(),
                    on.to_owned(),
                ),
                (
                    "serverless.store.get_hedge.after_millis".to_owned(),
                    after.to_owned(),
                ),
            ])
        };
        apply(&snap("true", "30"), None, &hedge);
        assert!(hedge.enabled());
        apply(&snap("false", "oops"), None, &hedge);
        assert!(hedge.enabled(), "a refused snapshot keeps what is in force");
        apply(&BTreeMap::new(), None, &hedge);
        assert!(
            !hedge.enabled(),
            "a snapshot without the key is the default: off"
        );
    }
}
