//! A durable `PersistedState` over the host's files on the node's disk.
//!
//! Like 3.10.0's `GatewayMetaState.LucenePersistedState`, it keeps the
//! term, the version and the metadata of the last accepted state, never
//! routing or nodes, and writes incrementally: an index's metadata is
//! written only when its version is new, then one manifest names them all.
//! A term change rewrites the manifest alone. The node id is kept with
//! them, so a restarted node is the same voter.
//!
//! Every write goes through [`Files::write_durable`] before the call
//! returns; the manifest is written last, so a crash leaves the previous
//! manifest and its files, or the new one and its files. Index files no
//! manifest names are removed after a manifest write and at open.

mod files;
pub mod format;

pub use files::{Files, MemFiles};

use std::collections::BTreeSet;

use oss_stock_cluster_state::blocks::ClusterBlocks;
use oss_stock_cluster_state::custom::CustomRegistry;
use oss_stock_cluster_state::metadata::coordination::CoordinationMetadata;
use oss_stock_cluster_state::metadata::parts::StringMap;
use oss_stock_cluster_state::{
    ClusterState, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, Settings, WireCtx,
};
use oss_transport::version::WireVersion;

use crate::persisted::{PersistError, PersistedState, UNKNOWN_CLUSTER_UUID};
use format::{INDEX_PREFIX, IndexRef, MANIFEST, Manifest};

/// The persisted state on the node's disk.
pub struct DiskPersistedState<F> {
    files: F,
    registry: CustomRegistry,
    limit: usize,
    node_id: String,
    term: i64,
    accepted: ClusterState,
    written: BTreeSet<String>,
    poisoned: bool,
}

impl<F: Files> DiskPersistedState<F> {
    /// Opens what `files` hold, or starts empty in `cluster_name` with the
    /// node id `new_node_id` gives. `limit` bounds one file, as the node's
    /// largest cluster state does. Index files no manifest names are
    /// removed.
    ///
    /// # Errors
    ///
    /// A file cannot be read, is damaged or does not decode: the node must
    /// not start as a voter on a state it cannot trust.
    pub fn open(
        files: F,
        registry: CustomRegistry,
        limit: usize,
        cluster_name: &str,
        new_node_id: impl FnOnce() -> String,
    ) -> Result<Self, PersistError> {
        let ctx = ctx(&registry)?;
        let Some(bytes) = files.read(MANIFEST)? else {
            return Ok(Self {
                files,
                registry,
                limit,
                node_id: new_node_id(),
                term: 0,
                accepted: empty_state(cluster_name),
                written: BTreeSet::new(),
                poisoned: false,
            });
        };
        let manifest = format::read_manifest(&bytes, &ctx)?;
        let mut global = manifest.global;
        let mut written = BTreeSet::new();
        for index in &manifest.indices {
            let bytes = files.read(&index.file)?.ok_or_else(|| PersistError {
                message: format!("the manifest names {}, which is missing", index.file),
            })?;
            let decoded = format::read_index(&index.file, &bytes)?;
            if decoded.name != index.name || format::index_file(&decoded) != index.file {
                return Err(PersistError {
                    message: format!("{} does not hold index {}", index.file, index.name),
                });
            }
            global.indices.insert(index.name.clone(), decoded);
            // ALLOC: one name per index of the last accepted state.
            written.insert(index.file.clone());
        }
        let mut state = empty_state(&manifest.cluster_name);
        state.version = manifest.version;
        state.state_uuid = manifest.state_uuid;
        state.metadata = global;
        let mut opened = Self {
            files,
            registry,
            limit,
            node_id: manifest.node_id,
            term: manifest.term,
            accepted: state,
            written,
            poisoned: false,
        };
        opened.remove_unnamed()?;
        Ok(opened)
    }

    /// This node's id, kept across restarts.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The host's files.
    pub fn files(&self) -> &F {
        &self.files
    }

    /// Gives the files back, as a restart would find them.
    pub fn into_files(self) -> F {
        self.files
    }

    fn check_usable(&self) -> Result<(), PersistError> {
        if self.poisoned {
            return Err(PersistError {
                message: "an earlier write failed; reopen the persisted state".into(),
            });
        }
        Ok(())
    }

    /// Writes the manifest of `term` and `state`, whose index files are on
    /// disk.
    fn write_manifest(&mut self, term: i64, state: &ClusterState) -> Result<(), PersistError> {
        let ctx = ctx(&self.registry)?;
        let manifest = Manifest {
            node_id: self.node_id.clone(),
            term,
            cluster_name: state.cluster_name.clone(),
            version: state.version,
            state_uuid: state.state_uuid.clone(),
            global: without_indices(&state.metadata),
            indices: state
                .metadata
                .indices
                .iter()
                .map(|(name, index)| IndexRef {
                    name: name.clone(),
                    file: format::index_file(index),
                })
                .collect(),
        };
        let bytes = format::write_manifest(&manifest, &ctx, self.limit)?;
        self.files.write_durable(MANIFEST, &bytes)
    }

    fn remove_unnamed(&mut self) -> Result<(), PersistError> {
        // LIST: the node's own local directory, never the object store; at
        // open and after a manifest that dropped an index.
        for name in self.files.list()? {
            if name.starts_with(INDEX_PREFIX) && !self.written.contains(&name) {
                self.files.remove(&name)?;
            }
        }
        Ok(())
    }

    fn poison_on_error<T>(&mut self, result: Result<T, PersistError>) -> Result<T, PersistError> {
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn accept(&mut self, state: ClusterState) -> Result<(), PersistError> {
        // ALLOC: one name per index of the state accepted.
        let mut wanted = BTreeSet::new();
        for (_, index) in state.metadata.indices.iter() {
            let file = format::index_file(index);
            if !self.written.contains(&file) {
                let bytes = format::write_index(index, self.limit)?;
                self.files.write_durable(&file, &bytes)?;
            }
            wanted.insert(file);
        }
        self.write_manifest(self.term, &state)?;
        let dropped = self.written.difference(&wanted).next().is_some();
        self.written = wanted;
        self.accepted = state;
        if dropped {
            self.remove_unnamed()?;
        }
        Ok(())
    }
}

impl<F: Files> PersistedState for DiskPersistedState<F> {
    fn current_term(&self) -> i64 {
        self.term
    }

    fn last_accepted(&self) -> &ClusterState {
        &self.accepted
    }

    fn set_current_term(&mut self, term: i64) -> Result<(), PersistError> {
        self.check_usable()?;
        // ALLOC: one copy of the accepted state's header and global metadata.
        let state = self.accepted.clone();
        let result = self.write_manifest(term, &state);
        self.poison_on_error(result)?;
        self.term = term;
        Ok(())
    }

    fn set_last_accepted(&mut self, state: ClusterState) -> Result<(), PersistError> {
        self.check_usable()?;
        let result = self.accept(state);
        self.poison_on_error(result)
    }
}

fn ctx(registry: &CustomRegistry) -> Result<WireCtx<'_>, PersistError> {
    WireCtx::new(WireVersion::SHELL, registry).map_err(|e| PersistError {
        message: format!("wire context: {e}"),
    })
}

/// The metadata without its indices: the manifest's part.
fn without_indices(metadata: &Metadata) -> Metadata {
    Metadata {
        version: metadata.version,
        cluster_uuid: metadata.cluster_uuid.clone(),
        cluster_uuid_committed: metadata.cluster_uuid_committed,
        coordination: metadata.coordination.clone(),
        transient_settings: metadata.transient_settings.clone(),
        persistent_settings: metadata.persistent_settings.clone(),
        hashes_of_consistent_settings: metadata.hashes_of_consistent_settings.clone(),
        indices: Map::new(),
        templates: metadata.templates.clone(),
        customs: metadata.customs.clone(),
    }
}

/// A node's state before it accepted any: term 0, version 0, no
/// configuration, an unknown cluster UUID.
pub fn empty_state(cluster_name: &str) -> ClusterState {
    ClusterState {
        cluster_name: cluster_name.to_owned(),
        version: 0,
        state_uuid: UNKNOWN_CLUSTER_UUID.to_owned(),
        metadata: Metadata {
            version: 0,
            cluster_uuid: UNKNOWN_CLUSTER_UUID.to_owned(),
            cluster_uuid_committed: false,
            coordination: CoordinationMetadata::default(),
            transient_settings: Settings::default(),
            persistent_settings: Settings::default(),
            hashes_of_consistent_settings: StringMap(GenericValue::Map {
                tag: 10,
                entries: Vec::new(),
            }),
            indices: Map::new(),
            templates: Map::new(),
            customs: Map::new(),
        },
        routing_table: RoutingTable::default(),
        nodes: DiscoveryNodes::default(),
        blocks: ClusterBlocks::default(),
        customs: Map::new(),
        minimum_cluster_manager_nodes: -1,
    }
}
