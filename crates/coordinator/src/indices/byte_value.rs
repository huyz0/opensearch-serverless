//! A byte size as a rollover condition reads one: a number and a unit
//! (`b`, `kb`, `mb`, `gb`, `tb`, `pb`, any case), the number whole or with a
//! fraction, and printed back in the largest unit it reaches.

/// A size in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteValue(u64);

const UNITS: [(&str, u64); 6] = [
    ("pb", 1 << 50),
    ("tb", 1 << 40),
    ("gb", 1 << 30),
    ("mb", 1 << 20),
    ("kb", 1 << 10),
    ("b", 1),
];

impl ByteValue {
    /// Wraps a count already expressed in bytes.
    #[must_use]
    pub fn from_bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    /// The size in bytes.
    #[must_use]
    pub fn bytes(self) -> u64 {
        self.0
    }

    /// The size in the largest unit it reaches, with one fraction digit
    /// when it is not zero: `5gb`, `1.5kb`.
    #[must_use]
    pub fn human(self) -> String {
        let (suffix, unit) = UNITS
            .iter()
            .map(|(s, u)| (*s, *u))
            .find(|(_, u)| self.0 >= *u)
            .unwrap_or(("b", 1));
        let whole = self.0.checked_div(unit).unwrap_or(0);
        let tenth = self
            .0
            .checked_rem(unit)
            .unwrap_or(0)
            .saturating_mul(10)
            .checked_div(unit)
            .unwrap_or(0);
        if tenth == 0 {
            // ALLOC: one short string.
            format!("{whole}{suffix}")
        } else {
            // ALLOC: one short string.
            format!("{whole}.{tenth}{suffix}")
        }
    }
}

/// Reads `text` as a size: a non-negative number, whole or with a fraction,
/// directly followed by a unit.
///
/// # Errors
///
/// The reason `text` is not a size.
pub fn parse(text: &str, name: &str) -> Result<ByteValue, String> {
    let lower = text.trim().to_ascii_lowercase();
    // The unit is the longest suffix that matches; `kb` before `b`.
    let Some((suffix, unit)) = UNITS.iter().find(|(s, _)| lower.ends_with(s)) else {
        // ALLOC: error path; one message.
        return Err(format!(
            "failed to parse setting [{name}] with value [{text}] as a size in bytes: unit is missing or unrecognized"
        ));
    };
    let number = lower.trim_end_matches(suffix).trim();
    let bad = || {
        // ALLOC: error path; one message.
        format!("failed to parse [{text}] for [{name}]: the number is not a non-negative size")
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(bad());
    }
    let whole: u64 = whole.parse().map_err(|_| bad())?;
    let mut bytes = whole.checked_mul(*unit).ok_or_else(bad)?;
    // The fraction's first nine digits, as a part of the unit.
    // ALLOC: at most nine digits.
    let digits: String = fraction.chars().take(9).collect();
    if !digits.is_empty() {
        let part: u64 = digits.parse().map_err(|_| bad())?;
        let scale = 10u64.saturating_pow(u32::try_from(digits.len()).unwrap_or(9));
        let extra = u128::from(part)
            .saturating_mul(u128::from(*unit))
            .checked_div(u128::from(scale))
            .unwrap_or(0);
        bytes = bytes
            .checked_add(u64::try_from(extra).map_err(|_| bad())?)
            .ok_or_else(bad)?;
    }
    Ok(ByteValue(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_reads_with_a_unit_and_prints_in_the_largest_one() {
        let read = |t: &str| parse(t, "max_size").map(ByteValue::bytes);
        assert_eq!(read("5gb"), Ok(5 << 30));
        assert_eq!(read("5GB"), Ok(5 << 30));
        assert_eq!(read("512b"), Ok(512));
        assert_eq!(read("1.5kb"), Ok(1536));
        assert_eq!(read("0b"), Ok(0));
        for bad in [
            "",
            "5",
            "gb",
            "-1gb",
            "1.gb.",
            "5 xb",
            "1e3gb",
            "99999999999pb",
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert_eq!(parse("5gb", "m").unwrap().human(), "5gb");
        assert_eq!(parse("1536b", "m").unwrap().human(), "1.5kb");
        assert_eq!(parse("5000mb", "m").unwrap().human(), "4.8gb");
        assert_eq!(parse("0b", "m").unwrap().human(), "0b");
    }
}
