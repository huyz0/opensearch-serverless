//! A node follows the cluster register while it runs: the plugin switches,
//! the checkpoint age, the Painless limits, and with the tail overlay on,
//! refresh visibility.

use std::sync::Arc;
use std::time::Duration;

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
fn apply(
    snapshot: &dyn Source,
    checkpoint: Option<&CheckpointAge>,
    get_hedge: &GetHedge,
    heartbeat: &super::heartbeat::ping::ModeCell,
) {
    heartbeat.apply(snapshot);
    if let Err(why) = get_hedge.apply(snapshot) {
        eprintln!("cluster settings: {why}; the read hedging in force is kept");
    }
    if let Some(age) = checkpoint
        && let Err(why) = age.apply(snapshot)
    {
        eprintln!("cluster settings: {why}; the checkpoint age in force is kept");
    }
    crate::painless_setting::apply_limits(snapshot);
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
) -> Result<Following, BootError> {
    let heartbeat = Arc::<super::heartbeat::ping::ModeCell>::default();
    let applying = Arc::clone(&heartbeat);
    let (handle, gates) = (assembled.tail_visibility(), node.live.clone());
    let checkpoint = assembled.role.checkpoint_age();
    let get_hedge = Arc::clone(&assembled.get_hedge);
    let plugin_settings = Arc::clone(&assembled.plugin_settings);
    let events = assembled.events.clone();
    let feed = ClusterFeed::new(store, &config.base, Arc::new(Live::new()))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    let live = Arc::clone(feed.live());
    let node = node_mode(config.refresh_visibility);
    let bloom_cap = assembled.role.bloom_cap_cell();
    let applied = Arc::clone(&live);
    let generation: Generation = Arc::new(move || applied.current().generation);
    let tick: Arc<dyn Fn() + Send + Sync> = {
        let handle = handle.clone();
        Arc::new(move || {
            if let Ok(true) = feed.read() {
                let held = feed.live().current();
                gates.apply(&*held);
                if let Some(cell) = &bloom_cap {
                    apply_bloom_cap(&*held, cell);
                }
                apply(&*held, checkpoint.as_ref(), &get_hedge, &applying);
                if let Some(handle) = &handle {
                    handle.set(visibility(&*held, node));
                }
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
        apply(
            &snap("true", "30"),
            None,
            &hedge,
            &crate::boot::heartbeat::ping::ModeCell::default(),
        );
        assert!(hedge.enabled());
        apply(
            &snap("false", "oops"),
            None,
            &hedge,
            &crate::boot::heartbeat::ping::ModeCell::default(),
        );
        assert!(hedge.enabled(), "a refused snapshot keeps what is in force");
        apply(
            &BTreeMap::new(),
            None,
            &hedge,
            &crate::boot::heartbeat::ping::ModeCell::default(),
        );
        assert!(
            !hedge.enabled(),
            "a snapshot without the key is the default: off"
        );
    }
}

/// Sets the term-filter cap the next publish reads from the register's
/// `serverless.search.prune.bloom_max_terms`, or its default when the register
/// holds none or a value the setting refuses.
fn apply_bloom_cap(held: &dyn Source, cell: &std::sync::atomic::AtomicUsize) {
    let setting = &crate::settings::prune_blooms::BLOOM_MAX_TERMS;
    let cap = held
        .value(setting.setting().key)
        .filter(|v| setting.setting().check(v).is_ok())
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| usize::try_from(setting.default()).unwrap_or(0));
    cell.store(cap, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
mod bloom_cap_tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn the_registers_value_is_followed_and_a_refused_one_falls_back_to_the_default() {
        let cell = AtomicUsize::new(7);
        let key = "serverless.search.prune.bloom_max_terms";
        let held = |v: &str| BTreeMap::from([(key.to_owned(), v.to_owned())]);
        apply_bloom_cap(&held("64"), &cell);
        assert_eq!(cell.load(Ordering::Relaxed), 64);
        apply_bloom_cap(&held("0"), &cell);
        assert_eq!(cell.load(Ordering::Relaxed), 0);
        apply_bloom_cap(&held("9999"), &cell);
        assert_eq!(cell.load(Ordering::Relaxed), 256);
        apply_bloom_cap(&BTreeMap::new(), &cell);
        assert_eq!(cell.load(Ordering::Relaxed), 256);
    }
}
