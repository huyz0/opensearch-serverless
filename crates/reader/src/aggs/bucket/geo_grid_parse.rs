//! The body of a `geohash_grid`, `geotile_grid` or `geohex_grid`:
//! `GeoGridAggregationBuilder`'s `ObjectParser` and its setters' checks at
//! OpenSearch 3.10.0, and the shard size its factory settles on.

use oss_doc::document::geo as point;

use crate::aggs::bucket::geo_cell::GridKind;
use crate::aggs::bucket::geo_grid::{Bounds, GeoGridSpec};
use crate::aggs::bucket::terms::suggested_shard_size;
use crate::dsl::error::DslError;
use crate::dsl::queries::geo_bounding_box::parse_box;
use crate::dsl::queries::geo_distance::point_failure;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{int_value, suggest};

/// Every key a grid declares.
const KEYS: &[&str] = &[
    "field",
    "missing",
    "precision",
    "size",
    "shard_size",
    "bounds",
];

/// The field and options of a grid body, the parser on its start.
pub fn parse_geo_grid_body(
    p: &mut Parser<'_>,
    kind: GridKind,
    name: &str,
) -> Result<(String, GeoGridSpec), DslError> {
    let type_name = kind.name();
    let mut field: Option<String> = None;
    let mut spec = GeoGridSpec::new(kind);
    let mut shard_size: Option<usize> = None;
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let token = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(token) => token,
        };
        if !KEYS.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[{type_name}] unknown field [{key}]{}", suggest(key, KEYS)),
                None,
            ));
        }
        let accepted = match key {
            "field" | "missing" => token == Kind::String,
            "bounds" => token == Kind::StartObject,
            _ => matches!(token, Kind::Number | Kind::String),
        };
        if !accepted {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[{type_name}] {key} doesn't support values of type: {}",
                    token.name()
                ),
                None,
            ));
        }
        let failed = |p: &Parser<'_>, cause: DslError| {
            DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!("[{type_name}] failed to parse field [{key}]"),
                Some(cause),
            )
        };
        match key {
            // ALLOC: one field name an aggregation, bounded by the body's recording.
            "field" => field = Some(p.text().to_owned()),
            "missing" => {
                spec.missing = Some(
                    point::string_point(p.text(), false)
                        .map_err(|e| failed(p, point_failure(&e)))?,
                );
            }
            "precision" => {
                if kind == GridKind::Geohash && is_distance(p.text()) {
                    return Err(DslError::unsupported(
                        "a distance as the [geohash_grid] aggregation's [precision]",
                    ));
                }
                let n = int_value(p).map_err(|e| failed(p, e))?;
                spec.precision = kind
                    .validate_precision(i64::from(n))
                    .map_err(|why| failed(p, DslError::illegal(why)))?;
            }
            "size" | "shard_size" => {
                let n = int_value(p).map_err(|e| failed(p, e))?;
                let Some(n) = usize::try_from(n).ok().filter(|n| *n > 0) else {
                    let setter = if key == "size" { "size" } else { "shardSize" };
                    return Err(failed(
                        p,
                        DslError::illegal(
                            // ALLOC: error path; one message.
                            format!("[{setter}] must be greater than 0. Found [{n}] in [{name}]"),
                        ),
                    ));
                };
                if key == "size" {
                    spec.size = n;
                } else {
                    shard_size = Some(n);
                }
            }
            _ => {
                let (top, left, bottom, right) = parse_box(p).map_err(|e| failed(p, e))?;
                // `GeoBoundingBox.isUnbounded`: a corner missing is no bounds.
                spec.bounds =
                    (!(top.is_nan() || left.is_nan() || bottom.is_nan() || right.is_nan()))
                        .then_some(Bounds {
                            top,
                            left,
                            bottom,
                            right,
                        });
            }
        }
    }
    let field = field.ok_or_else(|| {
        DslError::illegal("Required one of fields [field], but none were specified. ")
    })?;
    // `GeoGridAggregatorFactory`: no shard size asked for is the suggestion,
    // and no shard keeps fewer than the size.
    spec.shard_size = shard_size
        .unwrap_or_else(|| suggested_shard_size(spec.size))
        .max(spec.size);
    Ok((field, spec))
}

/// Whether `text` is a number with a unit of length (`100km`): what a
/// geohash grid reads as a distance, where this node reads none.
fn is_distance(text: &str) -> bool {
    let text = text.trim();
    let unit =
        text.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'));
    let number = text.strip_suffix(unit).unwrap_or_default();
    !number.is_empty() && !unit.is_empty() && unit.chars().all(|c| c.is_ascii_alphabetic())
}
