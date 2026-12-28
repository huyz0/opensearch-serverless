//! A numeric sort key's `missing` value: `XFieldComparatorSource.missingObject`
//! at OpenSearch 3.10.0, its text read as the field's number type reads it.

use crate::dsl::sort::Missing;
use crate::failure::Failure;
use crate::search::ShardError;

/// `NumberFormatException` as Java's `parseInt`, `parseLong` and
/// `parseDouble` throw it.
fn number_format(text: &str) -> ShardError {
    // ALLOC: error path; one message.
    let reason = format!("For input string: \"{text}\"");
    ShardError::bad_request(Failure::plain("number_format_exception", reason))
}

/// `NumberFormatException` as `Double.parseDouble` throws it: blank text,
/// once trimmed, is an "empty String".
fn double_format(text: &str) -> ShardError {
    if text.trim().is_empty() {
        return ShardError::bad_request(Failure::plain("number_format_exception", "empty String"));
    }
    number_format(text)
}

/// `Number.intValue()` of a number the parser read, whose long value is
/// `long`: an integer's low 32 bits, a decimal truncated and saturated.
fn number_int(text: &str, long: i64) -> i32 {
    // ARITH: the two Java narrowings, wrapping and saturating.
    #[allow(clippy::cast_possible_truncation)]
    if text.contains(['.', 'e', 'E']) {
        text.parse::<f64>().map_or(0, |v| v as i32)
    } else {
        long as i32
    }
}

/// `Long.parseLong` / `Integer.parseInt`: an optional sign and digits.
fn java_parse_integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `Number.longValue()` of a number the parser read: an integer's low 64
/// bits, a decimal truncated (and saturated, as a Java cast is).
fn number_long(text: &str) -> Option<i64> {
    if let Ok(v) = text.parse::<i64>() {
        return Some(v);
    }
    if !text.contains(['.', 'e', 'E']) {
        // ARITH: a `BigInteger`'s low 64 bits, as `longValue()` keeps them.
        #[allow(clippy::cast_possible_truncation)]
        return text.parse::<i128>().ok().map(|v| v as i64);
    }
    // A Java cast of a double to a long saturates, as Rust's does.
    #[allow(clippy::cast_possible_truncation)]
    text.parse::<f64>().ok().map(|v| v as i64)
}

/// How a key reads its values: `IndexFieldData.XFieldComparatorSource.reducedType`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reduced {
    Int,
    Long,
    Float,
    Double,
}

/// `missingObject(missingValue, reversed)` for a numeric key, in the
/// reduced type's own encoding: an int or a long as itself, a float or a
/// double as its bits.
pub(crate) fn missing_number(
    missing: Option<&Missing>,
    reverse: bool,
    ty: Reduced,
) -> Result<f64, ShardError> {
    let edge = match missing {
        None | Some(Missing::Last) => Some(false),
        Some(Missing::First) => Some(true),
        _ => None,
    };
    if let Some(first) = edge {
        let min = first ^ reverse;
        return Ok(match (ty, min) {
            (Reduced::Int, true) => f64::from(i32::MIN),
            (Reduced::Int, false) => f64::from(i32::MAX),
            // The long edges are not doubles: the caller reads them back.
            (Reduced::Long, true) => f64::NEG_INFINITY,
            (Reduced::Long, false) => f64::INFINITY,
            (_, true) => f64::NEG_INFINITY,
            (_, false) => f64::INFINITY,
        });
    }
    let (text, number) = match missing {
        Some(Missing::Number(t)) => (t.as_str(), true),
        Some(Missing::Text(t)) => (t.as_str(), false),
        _ => unreachable!("the edges returned above"),
    };
    match ty {
        Reduced::Int | Reduced::Long => {
            let v = if number {
                number_long(text)
            } else {
                java_parse_integer(text)
            }
            .ok_or_else(|| number_format(text))?;
            // ARITH: `intValue()` keeps the low 32 bits; `parseInt` refuses a
            // value out of range. A long is read back by `missing_long`.
            #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
            Ok(match ty {
                Reduced::Int if number => f64::from(number_int(text, v)),
                Reduced::Int => f64::from(i32::try_from(v).map_err(|_| number_format(text))?),
                _ => v as f64,
            })
        }
        Reduced::Float | Reduced::Double => {
            let parsed = if number {
                text.parse::<f64>().ok()
            } else {
                oss_doc::mapping::java_parse_double(text)
            };
            parsed.ok_or_else(|| double_format(text))
        }
    }
}

/// The long a long key's missing value is: the edges exactly.
pub(crate) fn missing_long(missing: Option<&Missing>, reverse: bool) -> Result<i64, ShardError> {
    if let Some(Missing::Number(t) | Missing::Text(t)) = missing {
        let number = matches!(missing, Some(Missing::Number(_)));
        let v = if number {
            number_long(t)
        } else {
            java_parse_integer(t)
        };
        return v.ok_or_else(|| number_format(t));
    }
    let v = missing_number(missing, reverse, Reduced::Long)?;
    Ok(if v < 0.0 { i64::MIN } else { i64::MAX })
}
