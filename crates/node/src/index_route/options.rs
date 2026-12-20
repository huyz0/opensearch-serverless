//! The switches a create reads when it parses a mapping.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::IndexService;

impl IndexService {
    /// Accepts `index.serverless.write_log: quorum` at create when `on`
    /// (`serverless.wal.node_log.quorum.enabled`); off, it answers 501, as
    /// no writer could open the index (docs/specs/hybrid-quorum-log).
    #[must_use]
    pub fn with_quorum_writes(mut self, on: bool) -> Self {
        self.quorum_writes = on;
        self
    }

    /// Accepts a `nested` object in a created index's mapping when `on`
    /// (`serverless.nested.enabled`); off, it is refused as unsupported.
    #[must_use]
    pub fn with_nested(self, on: bool) -> Self {
        self.with_nested_gate(Arc::new(on.into()))
    }

    /// Accepts `knn_vector` while `gate` reads true, as a running node's
    /// switch says.
    #[must_use]
    pub fn with_knn_gate(mut self, gate: Arc<AtomicBool>) -> Self {
        self.knn = gate;
        self
    }

    /// Accepts a new faiss `hnsw` `knn_vector` while `gate` reads true.
    #[must_use]
    pub fn with_knn_faiss_hnsw_gate(mut self, gate: Arc<AtomicBool>) -> Self {
        self.knn_faiss_hnsw = gate;
        self
    }

    /// Accepts `nested` while `gate` reads true.
    #[must_use]
    pub fn with_nested_gate(mut self, gate: Arc<AtomicBool>) -> Self {
        self.nested = gate;
        self
    }

    /// Accepts a new `wildcard` field while `gate` reads true.
    #[must_use]
    pub fn with_wildcard_gate(mut self, gate: Arc<AtomicBool>) -> Self {
        self.wildcard = gate;
        self
    }

    /// Whether a mapping may add a `wildcard` field now.
    pub(super) fn wildcard_on(&self) -> bool {
        self.wildcard.load(Ordering::Relaxed)
    }

    /// Whether a create accepts `knn_vector` now.
    pub(super) fn knn_on(&self) -> bool {
        self.knn.load(Ordering::Relaxed)
    }

    /// Whether a create accepts `nested` now.
    pub(super) fn nested_on(&self) -> bool {
        self.nested.load(Ordering::Relaxed)
    }

    /// Accepts a `geo_point` field in a created index's mapping when `on`
    /// (`serverless.geospatial.index_fields`); off, it is refused as unsupported.
    #[must_use]
    pub fn with_geo(mut self, on: bool) -> Self {
        self.geo = on;
        self
    }
}
