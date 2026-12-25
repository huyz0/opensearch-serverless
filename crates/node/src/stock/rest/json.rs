//! JSON pieces written the way Java's XContent (Jackson) writes them.

use std::fmt::Write as _;

/// Appends `s` as a quoted JSON string, escaped as Jackson escapes it.
pub(crate) fn string(out: &mut Vec<u8>, s: &str) {
    // Writing to a Vec cannot fail.
    let _ = oss_rest::write_json_str(out, s);
}

/// Appends `"name":` after a comma when the object already has a field.
pub(crate) fn key(out: &mut Vec<u8>, name: &str) {
    if !matches!(out.last(), Some(b'{') | None) {
        out.push(b',');
    }
    string(out, name);
    out.push(b':');
}

/// `"name":value` for a value already rendered.
pub(crate) fn raw(out: &mut Vec<u8>, name: &str, value: &str) {
    key(out, name);
    out.extend_from_slice(value.as_bytes());
}

/// `"name":"value"`.
pub(crate) fn text(out: &mut Vec<u8>, name: &str, value: &str) {
    key(out, name);
    string(out, value);
}

/// `"name":<number>` for any integer.
pub(crate) fn int(out: &mut Vec<u8>, name: &str, value: impl std::fmt::Display) {
    key(out, name);
    let mut s = String::new();
    let _ = write!(s, "{value}");
    out.extend_from_slice(s.as_bytes());
}

/// `"name":true|false`.
pub(crate) fn boolean(out: &mut Vec<u8>, name: &str, value: bool) {
    raw(out, name, if value { "true" } else { "false" });
}

/// A double as Jackson writes it: `Double.toString`, and NaN and the
/// infinities as quoted strings.
pub(crate) fn double(value: f64) -> String {
    if value.is_nan() {
        return "\"NaN\"".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "\"Infinity\""
        } else {
            "\"-Infinity\""
        }
        .to_owned();
    }
    let magnitude = value.abs();
    if magnitude != 0.0 && !(1e-3..1e7).contains(&magnitude) {
        // Java's computerized scientific notation: d.dddE[-]n.
        let s = format!("{value:e}");
        let (mantissa, exponent) = s.split_once('e').unwrap_or((&s, "0"));
        let mantissa = if mantissa.contains('.') {
            mantissa.to_owned()
        } else {
            format!("{mantissa}.0")
        };
        return format!("{mantissa}E{exponent}");
    }
    let s = format!("{value:?}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// `String.format(Locale.ROOT, "%1.1f%%", value)`. Java rounds the
/// shortest decimal that reads back as `value` half up, not the exact
/// binary value: 6.25 prints `6.3`.
pub(crate) fn percent(value: f64) -> String {
    if value.is_nan() {
        return "NaN%".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 {
            "Infinity%"
        } else {
            "-Infinity%"
        }
        .to_owned();
    }
    // Display gives the shortest round-trip digits, never an exponent.
    let shortest = format!("{}", value.abs());
    let (whole, frac) = shortest.split_once('.').unwrap_or((&shortest, ""));
    let mut digits: Vec<u8> = whole.bytes().map(|b| b.wrapping_sub(b'0')).collect();
    let mut bytes = frac.bytes().map(|b| b.wrapping_sub(b'0'));
    digits.push(bytes.next().unwrap_or(0));
    if bytes.next().is_some_and(|d| d >= 5) {
        // Carry from the tenths up.
        let mut at = digits.len();
        loop {
            if at == 0 {
                digits.insert(0, 1);
                break;
            }
            at = at.saturating_sub(1);
            if digits[at] == 9 {
                digits[at] = 0;
            } else {
                digits[at] = digits[at].saturating_add(1);
                break;
            }
        }
    }
    let tenths = digits.pop().unwrap_or(0);
    let whole: String = digits
        .iter()
        .map(|d| char::from(b'0'.saturating_add(*d)))
        .collect();
    let sign = if value.is_sign_negative() && (whole.bytes().any(|b| b != b'0') || tenths != 0) {
        "-"
    } else {
        ""
    };
    format!("{sign}{whole}.{tenths}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percents_round_half_up_as_javas_formatter() {
        assert_eq!(percent(6.25), "6.3%");
        assert_eq!(percent(81.25), "81.3%");
        assert_eq!(percent(66.66666666666666), "66.7%");
        assert_eq!(percent(100.0), "100.0%");
        assert_eq!(percent(99.95), "100.0%");
        assert_eq!(percent(0.0), "0.0%");
        assert_eq!(percent(0.04), "0.0%");
        assert_eq!(percent(f64::NAN), "NaN%");
    }

    #[test]
    fn doubles_read_as_java_writes_them() {
        assert_eq!(double(100.0), "100.0");
        assert_eq!(double(0.0), "0.0");
        assert_eq!(double(200.0 / 3.0), "66.66666666666667");
        assert_eq!(double(0.0001), "1.0E-4");
        assert_eq!(double(f64::NAN), "\"NaN\"");
        assert_eq!(percent(200.0 / 3.0), "66.7%");
    }

    #[test]
    fn fields_are_separated_by_commas() {
        let mut out = b"{".to_vec();
        int(&mut out, "a", 1);
        boolean(&mut out, "b", true);
        text(&mut out, "c", "x\"y");
        out.push(b'}');
        assert_eq!(out, br#"{"a":1,"b":true,"c":"x\"y"}"#);
    }
}
