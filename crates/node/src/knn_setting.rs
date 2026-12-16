//! Whether this node's index admin accepts a `knn_vector` field (the shell's
//! k-NN plugin being installed).

use oss_types::settings::{BoolSetting, Scope, Setting};

/// `serverless.knn.enabled`: whether a create-index request may map a
/// `knn_vector` field. Default `true`: the `knn` query serves the field, a
/// search adds no request over a non-vector index's (docs/knn-measurements.md),
/// and an index with no vector field is unaffected. Off, an index with one is
/// refused as unsupported and stays on a Java writer.
pub const KNN_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.knn.enabled",
    true,
    Scope::Node,
    "Accept the knn_vector field type in a created index's mapping and index its vectors. \
     An index that does not set index.knn takes it as true.",
);

/// `serverless.knn.faiss_hnsw.enabled`: whether a create or mapping update may
/// map a `knn_vector` with an `hnsw` method on the `faiss` engine, the stock
/// plugin's default. The node stores a Lucene HNSW graph under the engine name
/// the client wrote, so `ef_search` is not Faiss's and files do not interchange
/// with a Faiss reader. Default `true`: stock mappings and templates name this
/// engine, and refusing them breaks stock clients on the first call. Off, a new
/// field of that kind is refused as unsupported; fields already stored stay.
pub const KNN_FAISS_HNSW: BoolSetting = BoolSetting::new(
    "serverless.knn.faiss_hnsw.enabled",
    true,
    Scope::Node,
    "Accept a new knn_vector with an hnsw method on the faiss engine, served by the Lucene graph codec.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[KNN_ENABLED.setting(), KNN_FAISS_HNSW.setting()];
