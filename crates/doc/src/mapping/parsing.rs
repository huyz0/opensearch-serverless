//! Mapping parse policy for fresh requests, stored descriptors and updates.

use super::{Limits, Mapping, MappingError, ParseOptions};

impl Mapping {
    pub(super) fn parse_inner(
        text: &[u8],
        options: ParseOptions,
        pinned: bool,
        stored: bool,
        previous: Option<super::knn_admission::Update<'_>>,
        limits: Limits,
    ) -> Result<Self, MappingError> {
        let mut mapping = Self::parse_unwrapped(text)
            .and_then(|m| m.check_join().map(|()| m))
            .map_err(MappingError::failed_to_parse)?;
        mapping.limits = limits;
        let before = previous.as_ref().map(|p| p.mapping);
        mapping.apply_knn_mode(options, stored, before)?;
        if !stored {
            mapping.check_new_knn_encoders()?;
            mapping.check_native_ann_admission(before)?;
            if !options.faiss_hnsw {
                mapping.check_new_faiss_hnsw(previous)?;
            }
        }
        mapping.check_nested(options)?;
        mapping.check_wildcard(options, before)?;
        mapping.check_binary()?;
        mapping.check_constant()?;
        mapping.check_aliases()?;
        mapping.check_geo(options)?;
        mapping.check_percolator(options)?;
        if !pinned {
            mapping.check_ext_analyzers()?;
        }
        if !options.custom_analyzers {
            mapping.check_no_custom_analyzers()?;
        }
        // `MapperService` checks the limits after the parse, unwrapped.
        // A stored mapping was checked against its index's limits when it was accepted.
        if !stored {
            mapping.check_limits()?;
        }
        Ok(mapping.preserve_stored_engine_omissions(stored))
    }
}
