//! A node follows the cluster register while it runs: the plugin switches,
//! the checkpoint age, the Painless limits, and with the tail overlay on,
//! refresh visibility.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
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

    /// The mode the writer is in, when the overlay is on.
    pub(super) fn mode(&self) -> Option<RefreshVisibility> {
        self.handle.as_ref().map(VisibilityHandle::writer_mode)
    }
}

/// Puts the settings a register snapshot names in force beside the plugin
/// switches: the checkpoint age commits are staged for, when they are, and
/// the Painless limits. A value out of bounds keeps the one in force.
fn apply(snapshot: &dyn Source, checkpoint: Option<&CheckpointAge>) {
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
    let (handle, gates) = (assembled.tail_visibility(), node.live.clone());
    let checkpoint = assembled.role.checkpoint_age();
    let feed = ClusterFeed::new(store, &config.base, Arc::new(Live::new()))
        .map_err(|e| BootError::Cluster(e.to_string()))?;
    let live = Arc::clone(feed.live());
    let node = node_mode(config.refresh_visibility);
    let applied = Arc::clone(&live);
    let generation: Generation = Arc::new(move || applied.current().generation);
    let tick: Arc<dyn Fn() + Send + Sync> = {
        let handle = handle.clone();
        Arc::new(move || {
            if let Ok(true) = feed.read() {
                let held = feed.live().current();
                gates.apply(&*held);
                apply(&*held, checkpoint.as_ref());
                if let Some(handle) = &handle {
                    handle.set(visibility(&*held, node));
                }
            }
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
        _thread: thread,
    })
}
