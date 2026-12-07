//! Whether a cold open prefetches its files, and the memory it holds while
//! it does.
//!
//! The setting resolves for each open as the index's, else the cluster
//! register's, else the node's, else on. A prefetching open holds the bytes
//! its plan reads from the `open_indexes` pool until the open returns: a
//! pool with no room for them opens the shard without prefetch, as an
//! open that reads file by file does, and closes no other index for it.

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_mem::{Pool, Reservation};
use oss_reader::prefetch::{self, OpenPrefetch};
use oss_reader::{IndexMeta, ShardFiles};
use oss_types::settings::{BoolSetting, Layers, Live, Scope, Setting};

use super::SearchService;

/// `serverless.reader.open_prefetch.enabled`: whether a cold open reads the
/// files it reads whole in one round. Default `true`: measured to cut a cold
/// open from six round trips to three with no more requests.
pub const OPEN_PREFETCH_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.reader.open_prefetch.enabled",
    true,
    Scope::Node,
    "On a cold open, fetch the files the engine reads whole in one round.",
);

/// `index.serverless.reader.open_prefetch.enabled`: one index's override of
/// [`OPEN_PREFETCH_ENABLED`].
pub const INDEX_OPEN_PREFETCH_ENABLED: BoolSetting = BoolSetting::new(
    "index.serverless.reader.open_prefetch.enabled",
    true,
    Scope::Index,
    "Whether a cold open of this index fetches the files the engine reads \
     whole in one round, whatever the cluster says.",
);

/// `serverless.reader.open_prefetch.skip_resident`: whether an open's
/// prefetch leaves out the files the page cache's disk tier already holds.
/// Default `true`: a reopen after a push re-read every small and pinned file
/// of the commit from the object store, held locally or not; skipping the
/// held ones cut a warm reopen of a four-segment index from 15 requests to
/// 2 (emulator, provisional), and a node without a disk tier holds nothing,
/// so it is unchanged. The cost: a file evicted between the plan and the
/// engine's read is fetched then, one more round.
pub const OPEN_PREFETCH_SKIP_RESIDENT: BoolSetting = BoolSetting::new(
    "serverless.reader.open_prefetch.skip_resident",
    true,
    Scope::Node,
    "On an open, do not prefetch files the disk tier already holds.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    OPEN_PREFETCH_ENABLED.setting(),
    INDEX_OPEN_PREFETCH_ENABLED.setting(),
    OPEN_PREFETCH_SKIP_RESIDENT.setting(),
];

/// The layers above an index's own settings.
pub(super) struct Layered {
    cluster: Arc<Live>,
    node: BTreeMap<String, String>,
}

impl Layered {
    /// Layers over the cluster register's live settings and the node's own.
    pub(super) fn new(cluster: Arc<Live>, node: BTreeMap<String, String>) -> Self {
        Self { cluster, node }
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs the cluster register's live settings and this node's own,
    /// which decide how an open prefetches. Gives false when installed
    /// already.
    pub fn set_settings(&self, cluster: Arc<Live>, node: BTreeMap<String, String>) -> bool {
        self.layers.set(Layered::new(cluster, node)).is_ok()
    }

    /// `setting` resolved outside any index: the cluster register's value,
    /// else the node's, else its default.
    #[cfg(feature = "coordinator")]
    pub(crate) fn node_bool(&self, setting: &BoolSetting) -> bool {
        let none = BTreeMap::new();
        let (cluster, node) = match self.layers.get() {
            Some(layers) => (layers.cluster.current(), &layers.node),
            None => (Arc::default(), &none),
        };
        setting
            .resolve(
                setting,
                &Layers {
                    index: None,
                    cluster: cluster.as_ref(),
                    node,
                },
            )
            .map_or(setting.default(), |resolved| resolved.value)
    }

    /// `setting` resolved outside any index, as [`Self::node_bool`].
    #[cfg(feature = "coordinator")]
    pub(crate) fn node_int(&self, setting: &oss_types::settings::IntSetting) -> i32 {
        let none = BTreeMap::new();
        let (cluster, node) = match self.layers.get() {
            Some(layers) => (layers.cluster.current(), &layers.node),
            None => (Arc::default(), &none),
        };
        setting
            .resolve(
                setting,
                &Layers {
                    index: None,
                    cluster: cluster.as_ref(),
                    node,
                },
            )
            .map_or(setting.default(), |resolved| resolved.value)
    }

    /// Whether an open of an index with `meta` prefetches, by the setting.
    pub fn prefetch_enabled(&self, meta: &IndexMeta) -> bool {
        let none = BTreeMap::new();
        let (cluster, node) = match self.layers.get() {
            Some(layers) => (layers.cluster.current(), &layers.node),
            None => (Arc::default(), &none),
        };
        OPEN_PREFETCH_ENABLED
            .resolve(
                &INDEX_OPEN_PREFETCH_ENABLED,
                &Layers {
                    index: Some(&meta.settings),
                    cluster: cluster.as_ref(),
                    node,
                },
            )
            .map_or(OPEN_PREFETCH_ENABLED.default(), |resolved| resolved.value)
    }

    /// [`OPEN_PREFETCH_SKIP_RESIDENT`] resolved outside any index: the
    /// cluster register's value, else the node's, else on.
    fn skip_resident(&self) -> bool {
        let none = BTreeMap::new();
        let (cluster, node) = match self.layers.get() {
            Some(layers) => (layers.cluster.current(), &layers.node),
            None => (Arc::default(), &none),
        };
        OPEN_PREFETCH_SKIP_RESIDENT
            .resolve(
                &OPEN_PREFETCH_SKIP_RESIDENT,
                &Layers {
                    index: None,
                    cluster: cluster.as_ref(),
                    node,
                },
            )
            .map_or(OPEN_PREFETCH_SKIP_RESIDENT.default(), |resolved| {
                resolved.value
            })
    }

    /// How the open of `files` prefetches, and the `open_indexes` bytes
    /// that hold while it does, held until the guard drops; off, with
    /// nothing held, when the setting is off or the pool has no room.
    pub fn open_prefetch(
        &self,
        files: &ShardFiles,
        meta: &IndexMeta,
    ) -> (OpenPrefetch, Option<Reservation>) {
        if !self.prefetch_enabled(meta) {
            return (OpenPrefetch::off(), None);
        }
        let mut config = OpenPrefetch {
            skip_resident: self.skip_resident(),
            ..OpenPrefetch::default()
        };
        if self.local_copies().is_some() {
            // A joined range would cross extent edges and miss the copies.
            config.gap_bytes = 0;
        }
        let ranges = prefetch::plan_for_cache(files, &self.cache, &|_| false, &config);
        let planned = prefetch::planned_bytes(&ranges);
        if prefetch::stages_disk_hnsw(&self.cache) {
            // Removing resident files can make a formerly oversized range fit.
            config.max_bytes = planned;
        }
        let bytes = usize::try_from(planned).unwrap_or(usize::MAX);
        match self.budget.try_reserve(Pool::OpenIndexes, bytes) {
            Ok(held) => (config, Some(held)),
            Err(_) => (OpenPrefetch::off(), None),
        }
    }
}
