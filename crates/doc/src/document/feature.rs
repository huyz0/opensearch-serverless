//! A `rank_feature` value, as `RankFeatureFieldMapper.parseCreateField`
//! (modules/mapper-extras, OpenSearch 3.10.0) reads it and Lucene's
//! `FeatureField` checks it.

use crate::mapping::java_parse_double;
use crate::mapping::json::java_float;
use crate::mapping::{Leaf, MappingError, Value};

use super::reader::{At, Tok};
use super::values::{FieldValue, Taken, coercion};

/// `RankFeatureFieldMapper.parseCreateField`'s read: `null` is skipped,
/// any other value read by `parser.floatValue()`, a string through
/// `Float.parseFloat`.
pub(super) fn read(tok: &Tok, at: At) -> Result<Taken, MappingError> {
    let value = match tok {
        Tok::Null => return Ok(Taken::Nothing),
        Tok::Str(s) if s.trim_matches(|c: char| c <= ' ').is_empty() => {
            return Err(MappingError::number_format_empty());
        }
        Tok::Str(s) => java_parse_double(s).ok_or_else(|| MappingError::number_format(s))?,
        Tok::Num(t) => t.parse().unwrap_or(f64::NAN),
        other => {
            return Err(coercion(
                // ALLOC: error path; one message.
                &format!(
                    "Current token ({}) not numeric, cannot use numeric value accessors",
                    other.jackson_name()
                ),
                at,
            ));
        }
    };
    #[allow(clippy::cast_possible_truncation)]
    Ok(Taken::Value(FieldValue::Feature(value as f32)))
}

/// The rest of `parseCreateField` for a `rank_feature` value of the field
/// `full`, once read: a second value in the document (`indexed` holds its
/// fields so far) is refused, `1 / value` is taken when the field's
/// `positive_score_impact` is false, and `FeatureField`'s checks apply.
pub(super) fn rank_feature(
    leaf: &Leaf,
    full: &str,
    value: f32,
    indexed: &[(String, FieldValue)],
) -> Result<Taken, MappingError> {
    if indexed
        .iter()
        .any(|(n, v)| matches!(v, FieldValue::Feature(_)) && n == full)
    {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "[rank_feature] fields do not support indexing multiple values for the same field [{full}] in the same document"
        )));
    }
    let value = if leaf.get("positive_score_impact").is_none_or(Value::flag) {
        value
    } else {
        1.0 / value
    };
    let shown = java_float(value);
    if !value.is_finite() {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "featureValue must be finite, got: {shown} for feature {full} on field _feature"
        )));
    }
    if value < f32::MIN_POSITIVE {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "featureValue must be a positive normal float, got: {shown} for feature {full} on field _feature which is less than the minimum positive normal float: 1.17549435E-38"
        )));
    }
    Ok(Taken::Value(FieldValue::Feature(value)))
}
