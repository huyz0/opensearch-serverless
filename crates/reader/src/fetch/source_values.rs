//! How the `fields` API reads one `_source` value as a text, a whole number,
//! a double, a float or a half float, as the mappers' `parseSourceValue` do.

use std::io;

use super::source_map::Value;

/// `Double.toString` for a source number, or the digits of an integer.
pub(super) fn number_text(text: &str) -> String {
    if text.bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
        return crate::template::java_double(text.parse::<f64>().unwrap_or(f64::NAN));
    }
    let digits = text.trim_start_matches('-');
    if digits.bytes().all(|b| b == b'0') {
        // ALLOC: one number's text, bounded by the stored source.
        return "0".to_owned();
    }
    // ALLOC: as above.
    text.to_owned()
}

/// `value.toString()` of a source value.
pub(super) fn to_text(v: &Value<'_>) -> io::Result<String> {
    match v {
        // ALLOC: one value's text, bounded by the stored source.
        Value::Str(s) => Ok((*s).to_owned()),
        Value::Num(t) => Ok(number_text(t)),
        // ALLOC: one word.
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(io::Error::other("a [fields] value that is an object")),
    }
}

/// A whole number from a source value, truncating a decimal part as `coerce` does.
pub(super) fn to_whole(v: &Value<'_>) -> io::Result<i64> {
    let bad = || io::Error::other("a [fields] value that is not a number");
    let text = match v {
        Value::Num(t) | Value::Str(t) => *t,
        _ => return Err(bad()),
    };
    let plain = text.strip_prefix(['-', '+']).unwrap_or(text);
    if plain.is_empty() || !plain.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if matches!(v, Value::Num(_)) {
            // An exponent: a double, truncated.
            return float_whole(text);
        }
        return Err(bad());
    }
    let whole = plain.split('.').next().unwrap_or("");
    let n: i128 = whole.parse().map_err(|_| bad())?;
    let n = if text.starts_with('-') {
        n.saturating_neg()
    } else {
        n
    };
    i64::try_from(n).map_err(|_| io::Error::other("a [fields] value out of range"))
}

pub(super) fn float_whole(text: &str) -> io::Result<i64> {
    let d: f64 = text
        .parse()
        .map_err(|_| io::Error::other("a [fields] value that is not a number"))?;
    // A `long` of Java is `-2^63..2^63`; `as` would saturate beyond it.
    if !d.is_finite() || !(-9.223_372_036_854_776e18..9.223_372_036_854_776e18).contains(&d) {
        return Err(io::Error::other("a [fields] value out of range"));
    }
    // ARITH: none; `as` truncates towards zero, as the Java cast does, and the range is checked.
    #[allow(clippy::cast_possible_truncation)]
    Ok(d as i64)
}

/// `Double.parseDouble` of a source number or string.
pub(super) fn to_double(v: &Value<'_>) -> io::Result<f64> {
    let (Value::Num(t) | Value::Str(t)) = v else {
        return Err(io::Error::other("a [fields] value that is not a number"));
    };
    crate::numbers::java_double(t).map_err(|e| io::Error::other(e.reason))
}

/// `Float.floatValue` of a source number or string: the nearest float, finite.
pub(super) fn to_float(v: &Value<'_>) -> io::Result<f32> {
    // Java's `floatValue` rounds to the nearest float, as `as` does.
    #[allow(clippy::cast_possible_truncation)]
    let f = to_double(v)? as f32;
    finite(f64::from(f), "float")?;
    Ok(f)
}

/// `HALF_FLOAT.parse`: a float that is finite as a half.
pub(super) fn to_half(v: &Value<'_>) -> io::Result<f32> {
    // Java's `floatValue` rounds to the nearest float, as `as` does.
    #[allow(clippy::cast_possible_truncation)]
    let f = to_double(v)? as f32;
    let half = lucene_util::half_float::half_float_to_sortable_short(f);
    finite(
        f64::from(lucene_util::half_float::sortable_short_to_half_float(half)),
        "half_float",
    )?;
    Ok(f)
}

/// A value the mapper accepts: `NumberType.parse` refuses infinities and NaN.
pub(super) fn finite(d: f64, ty: &str) -> io::Result<f64> {
    if d.is_finite() {
        Ok(d)
    } else {
        // ALLOC: error path; one message.
        Err(io::Error::other(format!(
            "[{ty}] supports only finite values in a [fields] value"
        )))
    }
}
