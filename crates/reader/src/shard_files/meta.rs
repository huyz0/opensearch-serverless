//! What a search needs of an index, read from its descriptor register: the
//! index it holds, its settings, analysis and mapping.

use oss_format::{DescriptorRecord, IndexDescriptor, Register};

use super::IndexMeta;
use crate::error::ReaderError;

/// The index a descriptor register holds.
pub(crate) fn index_of(register: &[u8]) -> Result<IndexDescriptor<'_>, ReaderError> {
    match DescriptorRecord::parse(Register::parse(register)?.value)? {
        DescriptorRecord::Index(d) => Ok(d),
        DescriptorRecord::Tombstone => Err(ReaderError::Deleted),
        DescriptorRecord::Alias => Err(ReaderError::Alias),
    }
}

/// What a search needs of the index `descriptor` describes.
pub(crate) fn meta_of(descriptor: &IndexDescriptor<'_>) -> Result<IndexMeta, ReaderError> {
    if descriptor.settings.is_some_and(oss_format::is_restoring) {
        return Err(ReaderError::Restoring);
    }
    let settings = match descriptor.settings {
        Some(bytes) => oss_format::ClusterSettings::parse(bytes)?,
        None => oss_format::ClusterSettings::default(),
    };
    if ["index.blocks.read", oss_format::CLOSED_KEY]
        .iter()
        .any(|key| {
            matches!(
                settings.get(key),
                Some(oss_format::Setting::Value(on)) if on.trim() == "true"
            )
        })
    {
        // ALLOC: error path; one index name.
        return Err(ReaderError::ReadBlocked(descriptor.name.to_string()));
    }
    // An index that pins an analyzer reads its mapping with the pins it holds.
    let analysis = crate::custom_analysis::Defined::of(descriptor.settings)?;
    let mut pins: Vec<String> = crate::pin_settings::pins_of(&settings)?
        .into_iter()
        .map(|(pin, _)| pin.name)
        .collect(); // ALLOC: one name a pin, bounded by the descriptor's settings.
    // The analyzers the index defines are read as its pins are: a field that
    // names one is searched with it.
    pins.extend(
        analysis
            .registry()
            .into_iter()
            .flat_map(|r| r.names())
            .map(str::to_owned),
    );
    // Its normalizers, which a keyword field may name.
    pins.extend(
        analysis
            .registry()
            .into_iter()
            .flat_map(|r| r.normalizer_names())
            // ALLOC: one name a normalizer the index defines.
            .map(|n| format!("{}{n}", oss_doc::mapping::analyzers::NORMALIZER_PREFIX)),
    );
    let exact_knn = matches!(
        settings.get("index.knn"),
        Some(oss_format::Setting::Value(value)) if value.trim() == "false"
    );
    let mapping = if pins.is_empty() {
        crate::shared_mapping::shared_of(descriptor.mapping_escaped, exact_knn)?
    } else {
        crate::shared_mapping::pinned_of(descriptor.mapping_escaped, &pins, exact_knn)?
    };
    Ok(IndexMeta {
        on_disks: descriptor
            .settings
            .is_some_and(|s| !oss_format::EngineCaps::of_settings(s).segments_in_bucket),
        // ALLOC: one uuid an open index.
        uuid: descriptor.uuid.to_string(),
        number_of_shards: descriptor.number_of_shards,
        layout: descriptor
            .unit_layout
            .map(crate::index_layout::layout_of)
            .transpose()?,
        mapping,
        settings,
        analysis,
    })
}
