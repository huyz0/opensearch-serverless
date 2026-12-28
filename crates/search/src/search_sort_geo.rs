//! The `_geo_distance` sort as the engine's key: `GeoDistanceSortBuilder.build`
//! (server/src/main/java/org/opensearch/search/sort/) at OpenSearch 3.10.0,
//! over a `geo_point` field, always with OpenSearch's own comparator: its
//! distances are `SloppyMath.haversinMeters` of the same points as Lucene's
//! `LatLonDocValuesField.newDistanceSort`, so the values read back are the
//! same metres.

use std::sync::Arc;

use lucene_search::document::geo::OpenSearchGeoDistanceSort;
use lucene_search::top_field::SortField;
use oss_doc::document::geo as point;

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::queries::geo_distance::Validation;
use crate::dsl::sort_geo::GeoDistanceSort;
use crate::failure::Failure;
use crate::mapping::{FieldType, Mapping};
use crate::search::ShardError;
use crate::search_sort::KeyKind;

fn refused(kind: &'static str, reason: String) -> ShardError {
    ShardError::bad_request(Failure::plain(kind, reason))
}

/// An `OpenSearchException` the shard reports as it is.
fn refused_as_is(kind: &'static str, reason: String) -> ShardError {
    ShardError::bad_request(Failure::opensearch(kind, reason))
}

/// Lucene's `IllegalArgumentException` for an origin out of range.
fn out_of_range(reason: String) -> ShardError {
    ShardError::bad_request(Failure::plain("illegal_argument_exception", reason))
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
        Some(f)
            if matches!(
                f.ty,
                FieldType::Keyword
                    | FieldType::Int { .. }
                    | FieldType::Long
                    | FieldType::Float
                    | FieldType::Double
                    | FieldType::HalfFloat
                    | FieldType::Scaled(_)
            ) =>
        {
            // The Java casts the field's data to `IndexGeoPointFieldData`.
            let class = if f.ty == FieldType::Keyword {
                "SortedSetOrdinalsIndexFieldData"
            } else {
                "SortedNumericIndexFieldData"
            };
            // ALLOC: error path; one message.
            let class = format!("org.opensearch.index.fielddata.plain.{class}");
            let geo = "org.opensearch.index.fielddata.IndexGeoPointFieldData";
            return Err(ShardError {
                status: 500,
                failure: Failure::plain(
                    "class_cast_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "class {class} cannot be cast to class {geo} ({class} and {geo} are in unnamed module of loader 'app')"
                    ),
                ),
            });
        }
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

/// The origins of a sort as `GeoDistanceSortBuilder.build` leaves them: each
/// checked as the validation method says, or normalised.
fn validated_origins(
    points: &[(f64, f64)],
    validation: Validation,
    field: &str,
) -> Result<Vec<(f64, f64)>, ShardError> {
    // ALLOC: one origin a point of the body's recording.
    let mut origins = points.to_vec();
    if validation == Validation::Strict {
        for &(lat, lon) in &origins {
            if !(lat.is_finite() && (-90.0..=90.0).contains(&lat)) {
                return Err(refused_as_is(
                    "parse_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "illegal latitude value [{}] for [GeoDistanceSort] for field [{}].",
                        oss_doc::mapping::json::java_double(lat),
                        field
                    ),
                ));
            }
            if !(lon.is_finite() && (-180.0..=180.0).contains(&lon)) {
                return Err(refused_as_is(
                    "parse_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "illegal longitude value [{}] for [GeoDistanceSort] for field [{}].",
                        oss_doc::mapping::json::java_double(lon),
                        field
                    ),
                ));
            }
        }
    }
    if validation == Validation::IgnoreMalformed {
        for &(lat, lon) in &origins {
            if !(-90.0..=90.0).contains(&lat) {
                // ALLOC: error path; one message.
                return Err(out_of_range(format!(
                    "invalid latitude {}; must be between -90.0 and 90.0",
                    oss_doc::mapping::json::java_double(lat)
                )));
            }
            if !(-180.0..=180.0).contains(&lon) {
                // ALLOC: error path; one message.
                return Err(out_of_range(format!(
                    "invalid longitude {}; must be between -180.0 and 180.0",
                    oss_doc::mapping::json::java_double(lon)
                )));
            }
        }
    }
    if validation == Validation::Coerce {
        for origin in &mut origins {
            *origin = point::normalize(origin.0, origin.1);
        }
    }
    Ok(origins)
}

/// `GeoDistanceSortBuilder.build`.
pub(crate) fn geo_sort<S: ShardKind>(
    sort: &GeoDistanceSort,
    shard: &SearchShard<S>,
) -> Result<(SortField, KeyKind), ShardError> {
    check_field(shard.meta.mapping(), &sort.field, sort.ignore_unmapped)?;
    let origins = validated_origins(&sort.points, sort.validation, &sort.field)?;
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

    fn origin_failure(validation: Validation, point: (f64, f64)) -> Failure {
        validated_origins(&[point], validation, "p")
            .expect_err("refused")
            .failure
    }

    #[test]
    fn an_origin_is_checked_as_the_validation_method_says() {
        let strict = origin_failure(Validation::Strict, (91.0, 0.0));
        assert_eq!(strict.kind, "parse_exception");
        assert!(strict.opensearch);
        assert_eq!(
            strict.reason,
            "illegal latitude value [91.0] for [GeoDistanceSort] for field [p]."
        );
        let lon = origin_failure(Validation::Strict, (0.0, -181.0));
        assert_eq!(
            lon.reason,
            "illegal longitude value [-181.0] for [GeoDistanceSort] for field [p]."
        );
        let lucene = origin_failure(Validation::IgnoreMalformed, (0.0, 540.0));
        assert_eq!(lucene.kind, "illegal_argument_exception");
        assert_eq!(
            lucene.reason,
            "invalid longitude 540.0; must be between -180.0 and 180.0"
        );
        // Coerce wraps the point into range instead.
        let wrapped = validated_origins(&[(0.0, 540.0)], Validation::Coerce, "p").expect("wraps");
        assert_eq!(wrapped, [(0.0, 180.0)]);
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
        // Keyword and number data cannot be cast to geo point data.
        for (ty, class) in [
            ("keyword", "SortedSetOrdinals"),
            ("integer", "SortedNumeric"),
        ] {
            let cast =
                checked(&format!(r#"{{"k":{{"type":"{ty}"}}}}"#), "k", false).expect_err("refused");
            assert!(
                cast.contains(&format!("{class}IndexFieldData cannot be cast")),
                "{cast}"
            );
        }
        assert!(checked(r#"{"p":{"type":"geo_point"}}"#, "p", false).is_ok());
        assert!(checked(r#"{"p":{"type":"geo_point"}}"#, "nope", true).is_ok());
    }
}
