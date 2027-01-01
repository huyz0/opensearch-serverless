//! Small values every shard message carries.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/common/io/stream/StreamInput.java`
//! and `StreamOutput.java` at 3.10.0 (`readTimeValue`, `readOptionalStringArray`
//! and their writers), and `server/src/main/java/org/opensearch/search/fetch/subphase/FetchSourceContext.java`;
//! with the cap every reader puts on what it reserves ahead of decoding.

use oss_transport::stream::{Input, Output};

use crate::Error;

/// The most items a reader reserves before it has decoded any. A count is
/// checked against the bytes left, but nested readers each check against
/// nearly the same bytes, so reserving the whole count at every level of a
/// hit, an explanation, a generic value or an aggregation would hold many times the message in memory at
/// once. Past this many, a vector grows only with the items decoded.
pub(crate) const PREALLOC: usize = 16;

/// A vector for `count` items, with at most [`PREALLOC`] reserved.
pub(crate) fn preallocated<T>(count: usize) -> Vec<T> {
    // ALLOC: at most PREALLOC items.
    Vec::with_capacity(count.min(PREALLOC))
}

/// A duration as stock's `TimeValue` writes it: a count and its unit's
/// `TimeUnit` ordinal, kept as written so a round trip is byte-identical.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeValue {
    /// The count of units.
    pub duration: i64,
    /// `java.util.concurrent.TimeUnit`'s ordinal: 0 nanoseconds,
    /// 1 microseconds, 2 milliseconds, 3 seconds, 4 minutes, 5 hours, 6 days.
    pub unit: u8,
}

impl TimeValue {
    /// The ordinal of the last `TimeUnit`, days.
    const DAYS: u8 = 6;

    /// A count of milliseconds.
    pub const fn millis(duration: i64) -> Self {
        Self { duration, unit: 2 }
    }

    /// `TimeValue.millis()`: the whole milliseconds, toward zero; past what
    /// a long holds, its end.
    pub fn to_millis(self) -> i64 {
        match self.unit {
            0 => self.duration / 1_000_000,
            1 => self.duration / 1_000,
            2 => self.duration,
            3 => self.duration.saturating_mul(1_000),
            4 => self.duration.saturating_mul(60_000),
            5 => self.duration.saturating_mul(3_600_000),
            _ => self.duration.saturating_mul(86_400_000),
        }
    }

    /// `readTimeValue`: a zlong, then the unit's ordinal.
    ///
    /// # Errors
    ///
    /// A unit past days is malformed, as Java's array index is out of
    /// bounds.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let duration = input.zlong("a time value")?;
        let unit = input.byte("a time unit")?;
        if unit > Self::DAYS {
            return Err(Error::malformed("a time unit", "past the last unit"));
        }
        Ok(Self { duration, unit })
    }

    /// `writeTimeValue`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.zlong(self.duration)?;
        out.byte(self.unit)?;
        Ok(())
    }
}

/// `readOptionalStringArray`: a flag, then a string array.
///
/// # Errors
///
/// As [`Input::string_array`].
pub fn read_optional_strings(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<Vec<String>>, Error> {
    if input.bool(what)? {
        Ok(Some(input.string_array(what)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalStringArray`.
///
/// # Errors
///
/// Past the writer's limit.
pub fn write_optional_strings(
    out: &mut Output<'_>,
    values: Option<&[String]>,
) -> Result<(), Error> {
    match values {
        None => out.bool(false)?,
        Some(values) => {
            out.bool(true)?;
            write_strings(out, values)?;
        }
    }
    Ok(())
}

/// `writeStringArray` over owned strings.
///
/// # Errors
///
/// Past the writer's limit.
pub fn write_strings(out: &mut Output<'_>, values: &[String]) -> Result<(), Error> {
    out.count(values.len())?;
    values.iter().try_for_each(|value| out.string(value))?;
    Ok(())
}

/// A byte that names one of `count` enum constants (an ordinal or a wire
/// id from 0), or a refusal naming `what` and the byte.
///
/// # Errors
///
/// [`Error::Unsupported`] for a byte at or past `count`.
pub fn read_enum_byte(input: &mut Input<'_>, what: &'static str, count: u8) -> Result<u8, Error> {
    let value = input.byte(what)?;
    if value >= count {
        return Err(Error::unsupported(
            what,
            i8::from_be_bytes([value]).to_string(),
        ));
    }
    Ok(value)
}

/// What source a get or a search fetches (`FetchSourceContext`): whether
/// to fetch it, and the include and exclude patterns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FetchSource {
    /// Whether the source is fetched at all.
    pub fetch: bool,
    /// Include patterns.
    pub includes: Vec<String>,
    /// Exclude patterns.
    pub excludes: Vec<String>,
}

impl FetchSource {
    /// `readOptionalWriteable(FetchSourceContext::new)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read_optional(input: &mut Input<'_>) -> Result<Option<Self>, Error> {
        let what = "a fetch source context";
        if !input.bool(what)? {
            return Ok(None);
        }
        Ok(Some(Self {
            fetch: input.bool(what)?,
            includes: input.string_array(what)?,
            excludes: input.string_array(what)?,
        }))
    }

    /// `writeOptionalWriteable(fetchSourceContext)`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write_optional(value: Option<&Self>, out: &mut Output<'_>) -> Result<(), Error> {
        let Some(value) = value else {
            out.bool(false)?;
            return Ok(());
        };
        out.bool(true)?;
        out.bool(value.fetch)?;
        write_strings(out, &value.includes)?;
        write_strings(out, &value.excludes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reservation_covers_a_small_count_and_stops_at_the_cap() {
        assert!(preallocated::<u64>(3).capacity() >= 3);
        assert!(preallocated::<u64>(PREALLOC).capacity() >= PREALLOC);
        // The allocator may round up, but not to a declared count of a million.
        assert!(preallocated::<u64>(1 << 20).capacity() < 1 << 10);
    }

    #[test]
    fn a_time_value_in_milliseconds_is_java_s_whole_ones() {
        let millis = |duration, unit| TimeValue { duration, unit }.to_millis();
        let of_each_unit: Vec<i64> = (0..=6).map(|unit| millis(3_000_000, unit)).collect();
        assert_eq!(
            of_each_unit,
            [
                3,
                3_000,
                3_000_000,
                3_000_000_000,
                180_000_000_000,
                10_800_000_000_000,
                259_200_000_000_000
            ]
        );
        assert_eq!(millis(999_999, 0), 0);
        assert_eq!(millis(-999_999, 0), 0);
        assert_eq!(millis(-1, 2), -1);
        assert_eq!(millis(i64::MAX, 6), i64::MAX);
        assert_eq!(millis(i64::MIN, 3), i64::MIN);
    }

    #[test]
    fn a_time_value_is_a_zlong_and_a_unit() {
        let mut buf = Vec::new();
        TimeValue::millis(60_000)
            .write(&mut Output::new(&mut buf, 64))
            .unwrap();
        // zlong 60000 -> 120000 as a vlong, then 2 for milliseconds.
        assert_eq!(buf, [0xc0, 0xa9, 0x07, 2]);
        assert_eq!(
            TimeValue::read(&mut Input::new(&buf)).unwrap(),
            TimeValue::millis(60_000)
        );
        assert_eq!(
            TimeValue::read(&mut Input::new(&[0, 7])).unwrap_err(),
            Error::malformed("a time unit", "past the last unit")
        );
        assert_eq!(TimeValue::read(&mut Input::new(&[0, 6])).unwrap().unit, 6);
    }

    #[test]
    fn small_values_round_trip_and_refuse_unknown_constants() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        let fetch = FetchSource {
            fetch: true,
            includes: vec!["a*".to_owned()],
            excludes: vec![],
        };
        FetchSource::write_optional(Some(&fetch), &mut out).unwrap();
        FetchSource::write_optional(None, &mut out).unwrap();
        write_optional_strings(&mut out, Some(&["x".to_owned()])).unwrap();
        write_optional_strings(&mut out, None).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(FetchSource::read_optional(&mut input).unwrap(), Some(fetch));
        assert_eq!(FetchSource::read_optional(&mut input).unwrap(), None);
        assert_eq!(
            read_optional_strings(&mut input, "x").unwrap(),
            Some(vec!["x".to_owned()])
        );
        assert_eq!(read_optional_strings(&mut input, "x").unwrap(), None);
        assert_eq!(input.remaining(), 0);
        assert_eq!(
            read_enum_byte(&mut Input::new(&[2]), "a version type", 3).unwrap(),
            2
        );
        assert_eq!(
            read_enum_byte(&mut Input::new(&[3]), "a version type", 3).unwrap_err(),
            Error::unsupported("a version type", "3")
        );
        assert_eq!(
            read_enum_byte(&mut Input::new(&[0xff]), "a version type", 3).unwrap_err(),
            Error::unsupported("a version type", "-1")
        );
    }
}
