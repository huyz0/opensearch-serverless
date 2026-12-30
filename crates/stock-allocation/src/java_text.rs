//! Java's text for numbers in decider explanations: `Double.toString`
//! and `ByteSizeValue.toString`.

/// `Double.toString` (JDK 19 and later: the shortest digits that read
/// back, decimal between 10^-3 and 10^7, else `d.dddE±n`).
pub(crate) fn double(v: f64) -> String {
    if v.is_nan() {
        return "NaN".to_owned();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.to_owned();
    }
    let sign = if v.is_sign_negative() { "-" } else { "" };
    if v == 0.0 {
        return format!("{sign}0.0");
    }
    let abs = v.abs();
    let sci = format!("{abs:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if (1e-3..1e7).contains(&abs) {
        // ARITH: the exponent is within -3..=6 here.
        let point = exp.saturating_add(1);
        let len = i32::try_from(digits.len()).unwrap_or(i32::MAX);
        if point <= 0 {
            let zeros = "0".repeat(usize::try_from(point.unsigned_abs()).unwrap_or(0));
            return format!("{sign}0.{zeros}{digits}");
        }
        if point >= len {
            let zeros = "0".repeat(usize::try_from(point.saturating_sub(len)).unwrap_or(0));
            return format!("{sign}{digits}{zeros}.0");
        }
        let (whole, fraction) = digits.split_at(usize::try_from(point).unwrap_or(0));
        return format!("{sign}{whole}.{fraction}");
    }
    let (first, rest) = digits.split_at(1);
    let rest = if rest.is_empty() { "0" } else { rest };
    format!("{sign}{first}.{rest}E{exp}")
}

/// `Strings.format1Decimals(value, suffix)`: at most one decimal, kept
/// only when it is not zero.
pub(crate) fn one_decimal(value: f64, suffix: &str) -> String {
    let p = double(value);
    // As Java: `ix` is one past the dot, or 0 with none (NaN, Infinity).
    let ix = p.find('.').map_or(0, |d| d.saturating_add(1));
    let exponent = p.find('E').map_or("", |e| &p[e..]);
    let fraction = p[ix..].chars().next().unwrap_or('0');
    let whole = &p[..ix.saturating_sub(1)];
    if fraction == '0' {
        format!("{whole}{exponent}{suffix}")
    } else if ix == 0 {
        format!("{fraction}{exponent}{suffix}")
    } else {
        format!("{whole}.{fraction}{exponent}{suffix}")
    }
}

/// `ByteSizeValue.toString`.
pub(crate) fn byte_size(bytes: i64) -> String {
    const UNITS: [(i64, &str); 5] = [
        (1 << 50, "pb"),
        (1 << 40, "tb"),
        (1 << 30, "gb"),
        (1 << 20, "mb"),
        (1 << 10, "kb"),
    ];
    #[allow(clippy::cast_precision_loss)]
    // ARITH: Java's long-to-double conversions.
    for (unit, suffix) in UNITS {
        if bytes >= unit {
            return one_decimal(bytes as f64 / unit as f64, suffix);
        }
    }
    #[allow(clippy::cast_precision_loss)]
    // ARITH: as above.
    one_decimal(bytes as f64, "b")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_read_as_javas() {
        for (v, java) in [
            (15.0, "15.0"),
            (15.000_000_000_000_002, "15.000000000000002"),
            (0.001, "0.001"),
            (0.000_5, "5.0E-4"),
            (1.0e7, "1.0E7"),
            (1.234_5e10, "1.2345E10"),
            (9_999_999.5, "9999999.5"),
            (-2.5, "-2.5"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
            (100.0, "100.0"),
            (0.012_5, "0.0125"),
        ] {
            assert_eq!(double(v), java, "{v}");
        }
    }

    #[test]
    fn sizes_keep_one_decimal_unless_zero() {
        assert_eq!(byte_size(0), "0b");
        assert_eq!(byte_size(-1), "-1b");
        assert_eq!(byte_size(1023), "1023b");
        assert_eq!(byte_size(1024), "1kb");
        assert_eq!(byte_size(1536), "1.5kb");
        assert_eq!(byte_size((1 << 20) + (1 << 19) + 1), "1.5mb");
        assert_eq!(byte_size(10 << 30), "10gb");
        assert_eq!(byte_size(3 << 40), "3tb");
        assert_eq!(byte_size(1 << 50), "1pb");
        assert_eq!(one_decimal(1.0e20, "%"), "1E20%");
        assert_eq!(one_decimal(1.5e20, "%"), "1.5E20%");
        assert_eq!(one_decimal(f64::NAN, "%"), "N%");
    }
}
