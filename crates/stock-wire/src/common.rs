//! Small values every shard message carries.
//!
//! Ported from `libs/core/src/main/java/org/opensearch/core/common/io/stream/StreamInput.java`
//! and `StreamOutput.java` at 3.10.0: `readTimeValue` and `writeTimeValue`.

use oss_transport::stream::{Input, Output};

use crate::Error;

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
