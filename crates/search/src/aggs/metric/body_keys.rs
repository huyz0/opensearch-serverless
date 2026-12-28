//! The keys each metric's body declares, and `extended_stats`': `ExtendedStatsAggregationBuilder`'s
//! `ObjectParser` at OpenSearch 3.10.0 declares the values source's keys and
//! `sigma`, a double of at least 0.

use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};

/// The keys every metric here but `cardinality` declares
/// (`declareFields(PARSER, true, true, false)`: scriptable and formattable).
pub(super) const VALUES_SOURCE_KEYS: &[&str] =
    &["field", "missing", "value_type", "format", "script"];

/// `CardinalityAggregationBuilder`'s keys: `declareFields(PARSER, true,
/// false, false)`, not formattable, and its own three.
pub(super) const CARDINALITY_KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "script",
    "precision_threshold",
    "execution_hint",
    "rehash",
];

/// Every key `extended_stats` declares.
pub(super) const KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "format",
    "script",
    "sigma",
];

/// Every key `median_absolute_deviation` declares.
pub(super) const MAD_KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "format",
    "script",
    "compression",
];

/// `MedianAbsoluteDeviationAggregationBuilder`'s default `compression`.
pub(super) const MAD_COMPRESSION: f64 = 1000.0;

/// A `median_absolute_deviation`'s `compression`, the parser on it: a number
/// or numeric text, above 0 (the builder's setter), and at most
/// `percentiles::MAX_COMPRESSION`, as `percentiles` serves it.
pub(super) fn compression(p: &Parser<'_>, kind: Kind, name: &str) -> Result<f64, DslError> {
    let failed = |cause: DslError| {
        DslError::xcontent(
            p.location(),
            "[median_absolute_deviation] failed to parse field [compression]",
            Some(cause),
        )
    };
    let value = super::percentiles::double_value(kind, p.text()).map_err(failed)?;
    if value.is_nan() || value > super::percentiles::MAX_COMPRESSION {
        // ALLOC: error path; one number's text.
        let mut found = Vec::new();
        super::double::write_java_double(&mut found, value)
            .map_err(|e| failed(DslError::illegal(e.to_string())))?;
        // ALLOC: error path; one message.
        return Err(DslError::unsupported(&format!(
            "a [median_absolute_deviation] compression of [{}]",
            String::from_utf8_lossy(&found)
        )));
    }
    if value <= 0.0 {
        // ALLOC: error path; one number's text.
        let mut found = Vec::new();
        super::double::write_java_double(&mut found, value)
            .map_err(|e| failed(DslError::illegal(e.to_string())))?;
        let found = String::from_utf8_lossy(&found).into_owned();
        return Err(failed(DslError::illegal(
            // ALLOC: error path; one message.
            format!("[compression] must be greater than 0. Found [{found}] in [{name}]"),
        )));
    }
    Ok(value)
}

/// `sigma`'s value, the parser on it: a number or numeric text.
pub(super) fn sigma(p: &Parser<'_>, kind: Kind, name: &str) -> Result<f64, DslError> {
    let failed = |cause: DslError| {
        DslError::xcontent(
            p.location(),
            "[extended_stats] failed to parse field [sigma]",
            Some(cause),
        )
    };
    let value = super::percentiles::double_value(kind, p.text()).map_err(failed)?;
    if value < 0.0 {
        // ALLOC: error path; one number's text.
        let mut found = Vec::new();
        super::double::write_java_double(&mut found, value)
            .map_err(|e| failed(DslError::illegal(e.to_string())))?;
        let found = String::from_utf8_lossy(&found).into_owned();
        return Err(failed(DslError::illegal(
            // ALLOC: error path; one message.
            format!("[sigma] must be greater than or equal to 0. Found [{found}] in [{name}]"),
        )));
    }
    Ok(value)
}
