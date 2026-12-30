//! A durable `PersistedState` over the host's files on the node's disk.
//!
//! Like 3.10.0's `GatewayMetaState.LucenePersistedState`, it keeps the
//! term, the version and the metadata of the last accepted state, never
//! routing or nodes, and what the Java writes in its gateway form only:
//! no transient settings and no hashes of consistent settings. Every
//! metadata custom of 3.10.0 itself is written in that form; one a plugin
//! keeps for the API alone is kept here too. Writes are incremental within
//! a term: an index's metadata is written only when its version is new,
//! then one manifest names them all. A new term writes every index again,
//! under names carrying the term. A term change rewrites the manifest
//! alone. The node id is kept with them, so a restarted node is the same
//! voter.
//!
//! Every write goes through [`Files::write_durable`] before the call
//! returns; the manifest is written last, so a crash leaves the previous
//! manifest and its files, or the new one and its files. Index files no
//! manifest names are removed, best effort, after a manifest write that
//! dropped one and at open.

mod files;
pub mod format;

pub use files::{Files, MemFiles};

use std::collections::BTreeSet;
use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlocks;
use oss_stock_cluster_state::custom::CustomRegistry;
use oss_stock_cluster_state::metadata::coordination::CoordinationMetadata;
use oss_stock_cluster_state::metadata::parts::StringMap;
use oss_stock_cluster_state::{
    ClusterState, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, Settings, WireCtx,
};
use oss_transport::version::WireVersion;

use crate::persisted::{PersistError, PersistedState, UNKNOWN_CLUSTER_UUID};
use format::{FRAME_BYTES, INDEX_PREFIX, IndexRef, MANIFEST, Manifest};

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
    /// Opens what `files` hold, or starts empty with the node id
    /// `new_node_id` gives, written at once so a restart keeps it. The
    /// node id on disk is this node's: there is nothing to check it
    /// against. The state is named `cluster_name`, as the Java names it by
    /// the node's setting, never by its disk. `limit` bounds one file's
    /// body, as the node's largest cluster state does. Index files no
    /// manifest names are removed.
    ///
    /// # Errors
    ///
    /// A file cannot be read, is damaged, over the limit or does not
    /// decode, or the first manifest cannot be written: the node must not
    /// start as a voter on a state it cannot trust.
    pub fn open(
        files: F,
        registry: CustomRegistry,
        limit: usize,
        cluster_name: &str,
        new_node_id: impl FnOnce() -> String,
    ) -> Result<Self, PersistError> {
        let read_limit = limit.saturating_add(FRAME_BYTES);
        let Some(bytes) = files.read(MANIFEST, read_limit)? else {
            let mut fresh = Self {
                files,
                registry,
                limit,
                node_id: new_node_id(),
                term: 0,
                accepted: empty_state(cluster_name),
                written: BTreeSet::new(),
                poisoned: false,
            };
            let bytes = fresh.manifest_bytes(0, &fresh.accepted)?;
            write(&mut fresh.files, MANIFEST, &bytes)?;
            return Ok(fresh);
        };
        let manifest = format::read_manifest(&bytes, &ctx(&registry)?)?;
        let mut global = manifest.global;
        let mut written = BTreeSet::new();
        for index in &manifest.indices {
            let bytes = files
                .read(&index.file, read_limit)?
                .ok_or_else(|| PersistError {
                    message: format!("the manifest names {}, which is missing", index.file),
                })?;
            let decoded = format::read_index(&index.file, &bytes)?;
            let term = global.coordination.term;
            if decoded.name != index.name || format::index_file(&decoded, term) != index.file {
                return Err(PersistError {
                    message: format!("{} does not hold index {}", index.file, index.name),
                });
            }
            global.indices.insert(index.name.clone(), Arc::new(decoded));
            // ALLOC: one name per index of the last accepted state.
            written.insert(index.file.clone());
        }
        let mut state = empty_state(cluster_name);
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
        opened.remove_unnamed();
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

    /// The manifest of `term` and `state`, whose index files are on disk.
    fn manifest_bytes(&self, term: i64, state: &ClusterState) -> Result<Vec<u8>, PersistError> {
        let accepted_term = state.metadata.coordination.term;
        let manifest = Manifest {
            node_id: self.node_id.clone(),
            term,
            version: state.version,
            state_uuid: state.state_uuid.clone(),
            global: gateway_form(&state.metadata),
            // ALLOC: one entry per index of the state.
            indices: state
                .metadata
                .indices
                .iter()
                .map(|(name, index)| IndexRef {
                    name: name.clone(),
                    file: format::index_file(index, accepted_term),
                })
                .collect(),
        };
        format::write_manifest(&manifest, &ctx(&self.registry)?, self.limit)
    }

    /// Removes index files no manifest names. Best effort: the manifest is
    /// already durable, and a file left behind goes at the next open.
    fn remove_unnamed(&mut self) {
        // LIST: the node's own local directory, never the object store; at
        // open and after a manifest that dropped an index.
        let Ok(names) = self.files.list() else {
            return;
        };
        for name in names {
            if name.starts_with(INDEX_PREFIX) && !self.written.contains(&name) {
                self.files.remove(&name).ok();
            }
        }
    }

    fn poison_on_error<T>(&mut self, result: Result<T, PersistError>) -> Result<T, PersistError> {
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn accept(&mut self, state: ClusterState) -> Result<(), PersistError> {
        let term = state.metadata.coordination.term;
        // ALLOC: one name per index of the state accepted.
        let mut wanted = BTreeSet::new();
        for (_, index) in state.metadata.indices.iter() {
            let file = format::index_file(index, term);
            if !self.written.contains(&file) {
                let bytes = format::write_index(index, self.limit)?;
                write(&mut self.files, &file, &bytes)?;
            }
            wanted.insert(file);
        }
        let bytes = self.manifest_bytes(self.term, &state)?;
        write(&mut self.files, MANIFEST, &bytes)?;
        let dropped = self.written.difference(&wanted).next().is_some();
        self.written = wanted;
        self.accepted = state;
        if dropped {
            self.remove_unnamed();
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
        let result = self
            .manifest_bytes(term, &self.accepted)
            .and_then(|bytes| write(&mut self.files, MANIFEST, &bytes));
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

/// Writes `name` durably, naming it in the error.
fn write<F: Files>(files: &mut F, name: &str, bytes: &[u8]) -> Result<(), PersistError> {
    files.write_durable(name, bytes).map_err(|e| PersistError {
        message: format!("writing {name}: {}", e.message),
    })
}

fn ctx(registry: &CustomRegistry) -> Result<WireCtx<'_>, PersistError> {
    WireCtx::new(WireVersion::SHELL, registry).map_err(|e| PersistError {
        message: format!("wire context: {e}"),
    })
}

/// What the manifest keeps of the metadata: the Java's gateway form,
/// without indices, transient settings or hashes of consistent settings.
fn gateway_form(metadata: &Metadata) -> Metadata {
    Metadata {
        version: metadata.version,
        cluster_uuid: metadata.cluster_uuid.clone(),
        cluster_uuid_committed: metadata.cluster_uuid_committed,
        coordination: metadata.coordination.clone(),
        transient_settings: Settings::default(),
        persistent_settings: metadata.persistent_settings.clone(),
        hashes_of_consistent_settings: no_hashes(),
        indices: Map::new(),
        templates: metadata.templates.clone(),
        customs: metadata.customs.clone(),
    }
}

/// An empty map of hashes, as a state read from disk has.
fn no_hashes() -> StringMap {
    StringMap(GenericValue::Map {
        tag: 10,
        entries: Vec::new(),
    })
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
            hashes_of_consistent_settings: no_hashes(),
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
