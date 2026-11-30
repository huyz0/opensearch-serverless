//! The `_geo_distance` sort as the engine's key: `GeoDistanceSortBuilder.build`
//! (server/src/main/java/org/opensearch/search/sort/) at OpenSearch 3.10.0,
//! over a `geo_point` field, always with OpenSearch's own comparator: its
//! distances are `SloppyMath.haversinMeters` of the same points as Lucene's
//! `LatLonDocValuesField.newDistanceSort`, so the values read back are the
//! same metres.

use std::sync::Arc;

use lucene_search::document::geo::OpenSearchGeoDistanceSort;
use lucene_search::top_field::SortField;
use oss_blob::BlobStore;
use oss_doc::document::geo as point;

use crate::OpenShard;
use crate::dsl::queries::geo_distance::Validation;
use crate::dsl::sort_geo::GeoDistanceSort;
use crate::failure::Failure;
use crate::mapping::{FieldType, Mapping};
use crate::search::ShardError;
use crate::search_sort::KeyKind;

fn refused(kind: &'static str, reason: String) -> ShardError {
    ShardError::bad_request(Failure::plain(kind, reason))
}

/// The field a geo distance sort names: a `geo_point` with doc values, or
/// unmapped when the sort ignores it.
fn check_field(mapping: &Mapping, field: &str, ignore_unmapped: bool) -> Result<(), ShardError> {
    match mapping.get(field) {
        Some(f) if f.ty == FieldType::GeoPoint && !f.doc_values => {
            return Err(refused(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Can't load fielddata on [{}] because fielddata is unsupported on fields of \
                     type [geo_point]. Use doc values instead.",
                    field
                ),
            ));
        }
        Some(f) if f.ty == FieldType::GeoPoint => {}
        Some(f) => {
            return Err(refused(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "field [{}] is {}, and a geo distance sort needs a geo_point field",
                    field,
                    f.ty.refusal_name()
                ),
            ));
        }
        None if ignore_unmapped => {}
        None => {
            return Err(refused(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "failed to find mapper for [{}] for geo distance based sort",
                    field
                ),
            ));
        }
    }
    Ok(())
}

/// `GeoDistanceSortBuilder.build`.
pub(crate) fn geo_sort<S: BlobStore + 'static>(
    sort: &GeoDistanceSort,
    shard: &OpenShard<S>,
) -> Result<(SortField, KeyKind), ShardError> {
    check_field(&shard.meta.mapping, &sort.field, sort.ignore_unmapped)?;
    // ALLOC: one origin a point of the body's recording.
    let mut origins = sort.points.clone();
    if sort.validation == Validation::Strict {
        for &(lat, lon) in &origins {
            if !(lat.is_finite() && (-90.0..=90.0).contains(&lat)) {
                return Err(refused(
                    "opensearch_parse_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "illegal latitude value [{}] for [GeoDistanceSort] for field [{}].",
                        oss_doc::mapping::json::java_double(lat),
                        sort.field
                    ),
                ));
            }
            if !(lon.is_finite() && (-180.0..=180.0).contains(&lon)) {
                return Err(refused(
                    "opensearch_parse_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "illegal longitude value [{}] for [GeoDistanceSort] for field [{}].",
                        oss_doc::mapping::json::java_double(lon),
                        sort.field
                    ),
                ));
            }
        }
    }
    if sort.validation == Validation::Coerce {
        for origin in &mut origins {
            *origin = point::normalize(origin.0, origin.1);
        }
    }
    let source = OpenSearchGeoDistanceSort {
        origins,
        unit_meters: sort.unit_meters,
        mode: sort.mode,
        plane: sort.plane,
    };
    Ok((
        // ALLOC: one comparator source a sort key.
        SortField::with_source(&sort.field, Arc::new(source), !sort.ascending),
        KeyKind::Double,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(properties: &str, field: &str, ignore: bool) -> Result<(), String> {
        let mapping =
            Mapping::from_json(&format!(r#"{{"properties":{properties}}}"#)).expect("maps");
        check_field(&mapping, field, ignore).map_err(|e| e.failure.reason)
    }

    #[test]
    fn a_geo_point_without_doc_values_has_no_fielddata_to_sort_on() {
        let refused = checked(
            r#"{"p":{"type":"geo_point","doc_values":false}}"#,
            "p",
            false,
        )
        .expect_err("refused");
        assert!(
            refused.contains(
                "Can't load fielddata on [p] because fielddata is unsupported on fields of type [geo_point]. Use doc values instead."
            ),
            "{refused}"
        );
        // A keyword without doc values is another refusal, and a geo_point with them sorts.
        let keyword = checked(r#"{"k":{"type":"keyword","doc_values":false}}"#, "k", false)
            .expect_err("refused");
        assert!(keyword.contains("needs a geo_point field"), "{keyword}");
        assert!(checked(r#"{"p":{"type":"geo_point"}}"#, "p", false).is_ok());
        assert!(checked(r#"{"p":{"type":"geo_point"}}"#, "nope", true).is_ok());
    }
}
