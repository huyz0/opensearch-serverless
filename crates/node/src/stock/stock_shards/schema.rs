//! What a stock copy writes by, read from its index's metadata in the
//! applied state: the mapping, the segment format `index.codec` and
//! `index.knn` give, and the analyzers `index.analysis` defines. Java fixes
//! all but the mapping when the index is created or while it is closed, so
//! a copy reads them as it opens or recovers.

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_reader::custom_analysis::Defined;
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::SettingValue;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_engine::engine::Schema;

use super::super::catalog::mapping::{index_knn, stock_mapping};
use super::super::placement::UUID;
use super::merging::StockMerging;

/// The schema `state` gives the copies of `index` of `uuid`, merging under
/// `merging` when the member merges its stock copies.
///
/// # Errors
///
/// The index not in the state under that uuid, or its metadata not read.
pub(super) fn schema_in(
    state: &ClusterState,
    (index, uuid): (&str, &str),
    merging: Option<&StockMerging>,
) -> Result<Schema, String> {
    let metadata = state
        .metadata
        .indices
        .get(index)
        .filter(|m| m.settings.get(UUID).map(AsRef::<str>::as_ref) == Some(uuid))
        .ok_or_else(|| format!("[{index}] is not in the applied state"))?;
    let mut schema = schema_of(metadata).map_err(|e| format!("[{index}]: {e}"))?;
    schema.merging = merging.map(|m| m.of_index(index, uuid));
    schema.takes_merges = merging.is_some_and(StockMerging::off_lock);
    Ok(schema)
}

/// The schema of `index`'s copies.
///
/// # Errors
///
/// A mapping or analysis settings that do not read, named.
pub(super) fn schema_of(index: &IndexMetadata) -> Result<Schema, String> {
    let json = settings_json(index)?;
    let mut format = crate::writer::stored_codec::of(&json);
    format.index_knn = index_knn(index);
    format.stock_faiss_build_threshold =
        faiss_build_threshold(index.settings.get(APPROXIMATE_THRESHOLD));
    Ok(Schema {
        // ALLOC: one mapping a copy opened or recovered.
        mapping: Arc::new(stock_mapping(index)?),
        format,
        // ALLOC: the index's analyzers, once a copy opens or recovers;
        // copies of one settings version share them.
        analysis: Defined::of(Some(&json)).map_err(|e| e.0)?.0,
        merging: None,
        takes_merges: false,
    })
}

/// The k-NN plugin's dynamic index setting naming the fewest vectors a
/// segment's faiss field needs for a native index.
pub(super) const APPROXIMATE_THRESHOLD: &str = "index.knn.advanced.approximate_threshold";

/// The plugin's bounds on [`APPROXIMATE_THRESHOLD`]
/// (`INDEX_KNN_BUILD_VECTOR_DATA_STRUCTURE_THRESHOLD_MIN`/`_MAX`).
const THRESHOLD_BOUNDS: std::ops::RangeInclusive<i32> = -1..=i32::MAX - 2;

/// [`APPROXIMATE_THRESHOLD`] as set, or the plugin's default 0 when unset
/// or out of its bounds (Java refuses such a value when it is set).
pub(super) fn faiss_build_threshold(set: Option<&str>) -> i32 {
    set.and_then(|text| text.trim().parse().ok())
        .filter(|n| THRESHOLD_BOUNDS.contains(n))
        .unwrap_or(0)
}

/// The index's settings as a JSON object, lists as arrays.
///
/// # Errors
///
/// The settings not written as JSON.
fn settings_json(index: &IndexMetadata) -> Result<Vec<u8>, String> {
    // ALLOC: one entry a setting of the index, once a copy opens or recovers.
    let json: serde_json::Map<String, serde_json::Value> = index
        .settings
        .0
        .iter()
        .filter_map(|(key, value)| {
            let value = match value {
                SettingValue::Null => return None,
                SettingValue::String(s) => serde_json::Value::String(s.clone()),
                SettingValue::List(items) => serde_json::Value::Array(
                    items
                        .iter()
                        .cloned()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            };
            Some((key.clone(), value))
        })
        .collect();
    serde_json::to_vec(&json).map_err(|e| format!("index settings: {e}"))
}

/// The index's settings flat, single values only, and all of them as a
/// JSON object, lists as arrays.
///
/// # Errors
///
/// The settings not written as JSON.
pub(super) fn settings_of(
    index: &IndexMetadata,
) -> Result<(BTreeMap<String, String>, Vec<u8>), String> {
    // ALLOC: one entry a single-valued setting of the index, once a mapping
    // or settings version of a searched copy.
    let settings = index
        .settings
        .0
        .iter()
        .filter_map(|(key, value)| match value {
            SettingValue::String(s) => Some((key.clone(), s.clone())),
            SettingValue::Null | SettingValue::List(_) => None,
        })
        .collect();
    Ok((settings, settings_json(index)?))
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
