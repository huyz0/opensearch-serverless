//! A byte size as stock's `ByteSizeValue` reads a setting value.

// Read only by the writer's merge policy and the stock copies.
#![cfg(feature = "writer")]

/// A byte size as stock's `ByteSizeValue.parseBytesSizeValue` reads it:
/// `-1`, `0`, or a number (a fraction allowed) with one of the units `b`,
/// `k`/`kb`, `m`/`mb`, `g`/`gb`, `t`/`tb`, `p`/`pb`, case ignored.
pub(crate) fn bytes(key: &str, value: &str) -> Result<i64, String> {
    let text = value.trim().to_ascii_lowercase();
    if text == "-1" {
        return Ok(-1);
    }
    if text == "0" {
        return Ok(0);
    }
    let failed = || {
        format!(
            "failed to parse setting [{key}] with value [{value}] as a size in bytes: unit is missing or unrecognized"
        )
    };
    const UNITS: [(&str, u32); 11] = [
        ("kb", 10),
        ("mb", 20),
        ("gb", 30),
        ("tb", 40),
        ("pb", 50),
        ("k", 10),
        ("m", 20),
        ("g", 30),
        ("t", 40),
        ("p", 50),
        ("b", 0),
    ];
    let (number, shift) = UNITS
        .iter()
        .find_map(|(unit, shift)| text.strip_suffix(unit).map(|n| (n.trim(), *shift)))
        .ok_or_else(failed)?;
    let scale = 1u64 << shift;
    if let Ok(whole) = number.parse::<u64>() {
        return whole
            .checked_mul(scale)
            .and_then(|n| i64::try_from(n).ok())
            .ok_or_else(failed);
    }
    // Stock reads bytes (`b`) as a whole number only.
    if shift == 0 {
        return Err(failed());
    }
    let fraction: f64 = number.parse().map_err(|_| failed())?;
    if !fraction.is_finite() || fraction < 0.0 {
        return Err(failed());
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        clippy::float_arithmetic
    )]
    // ARITH: a finite, non-negative size times a power of two up to 2^50; the
    // cast saturates, as stock's `(long) (value * unit)` does.
    let n = (fraction * scale as f64) as u64;
    i64::try_from(n).map_err(|_| failed())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "index.merge.policy.max_merged_segment";

    // docs/specs/index-merge-policy AC-1
    #[test]
    fn sizes_are_read_as_stock_reads_them() {
        for (text, n) in [
            ("-1", -1),
            ("0", 0),
            ("40mb", 40 << 20),
            ("40M", 40 << 20),
            ("1gb", 1 << 30),
            ("512kb", 512 << 10),
            ("100b", 100),
            ("1.5gb", 3 << 29),
            (" 2tb ", 2 << 40),
        ] {
            assert_eq!(bytes(KEY, text), Ok(n), "{text}");
        }
        for bad in ["40", "fast", "1.5", "-2mb", "mb", "NaNgb", "1.5b"] {
            let err = bytes(KEY, bad).expect_err(bad);
            assert!(err.contains("unit is missing or unrecognized"), "{err}");
        }
    }
}
