//! `DocValueFormat` as a named writeable: how a sort value, a bucket key or
//! a metric is rendered.
//!
//! Ported from `server/src/main/java/org/opensearch/search/DocValueFormat.java`
//! at 3.10.0, with the names `SearchModule.registerValueFormats` registers.
//! `writeNamedWriteable` writes the name, then the format's own fields:
//! only `date_time` and `decimal` have any. A name a plugin registers is
//! refused.

use oss_transport::stream::{Input, Output};

use crate::Error;

/// A doc value format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocValueFormat {
    /// `raw`.
    Raw,
    /// `binary`.
    Binary,
    /// `geo_hash`.
    GeoHash,
    /// `geo_tile`.
    GeoTile,
    /// `bool`.
    Boolean,
    /// `ip`.
    Ip,
    /// `unsigned_long_shifted`.
    UnsignedLongShifted,
    /// `unsigned_long`.
    UnsignedLong,
    /// `date_time`: the formatter's pattern and print pattern, the zone id,
    /// and the resolution's ordinal (0 milliseconds, 1 nanoseconds).
    DateTime {
        /// The formatter's pattern.
        pattern: String,
        /// The print pattern, when it differs.
        print_pattern: Option<String>,
        /// The zone id.
        zone: String,
        /// `DateFieldMapper.Resolution`'s ordinal.
        resolution: i32,
    },
    /// `decimal`: a `DecimalFormat` pattern.
    Decimal(String),
}

impl DocValueFormat {
    /// The named writeable's name.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Binary => "binary",
            Self::GeoHash => "geo_hash",
            Self::GeoTile => "geo_tile",
            Self::Boolean => "bool",
            Self::Ip => "ip",
            Self::UnsignedLongShifted => "unsigned_long_shifted",
            Self::UnsignedLong => "unsigned_long",
            Self::DateTime { .. } => "date_time",
            Self::Decimal(_) => "decimal",
        }
    }

    /// `readNamedWriteable(DocValueFormat.class)` at 3.10.0.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a name stock's core does not register.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a doc value format";
        let name = input.string(what)?;
        Ok(match name.as_str() {
            "raw" => Self::Raw,
            "binary" => Self::Binary,
            "geo_hash" => Self::GeoHash,
            "geo_tile" => Self::GeoTile,
            "bool" => Self::Boolean,
            "ip" => Self::Ip,
            "unsigned_long_shifted" => Self::UnsignedLongShifted,
            "unsigned_long" => Self::UnsignedLong,
            "date_time" => Self::DateTime {
                pattern: input.string(what)?,
                print_pattern: input.optional_string(what)?,
                zone: input.string(what)?,
                resolution: match input.vint(what)? {
                    r @ (0 | 1) => r,
                    _ => return Err(Error::malformed(what, "an unknown date resolution")),
                },
            },
            "decimal" => Self::Decimal(input.string(what)?),
            _ => return Err(Error::unsupported(what, name)),
        })
    }

    /// `writeNamedWriteable(format)` at 3.10.0.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.string(self.name())?;
        match self {
            Self::DateTime {
                pattern,
                print_pattern,
                zone,
                resolution,
            } => {
                out.string(pattern)?;
                out.optional_string(print_pattern.as_deref())?;
                out.string(zone)?;
                out.vint(*resolution)?;
            }
            Self::Decimal(pattern) => out.string(pattern)?,
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(format: &DocValueFormat) -> Vec<u8> {
        let mut buf = Vec::new();
        format.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(&DocValueFormat::read(&mut input).unwrap(), format);
        assert_eq!(input.remaining(), 0);
        buf
    }

    #[test]
    fn every_core_format_round_trips_by_name() {
        let all = [
            DocValueFormat::Raw,
            DocValueFormat::Binary,
            DocValueFormat::GeoHash,
            DocValueFormat::GeoTile,
            DocValueFormat::Boolean,
            DocValueFormat::Ip,
            DocValueFormat::UnsignedLongShifted,
            DocValueFormat::UnsignedLong,
            DocValueFormat::Decimal("#.##".to_owned()),
            DocValueFormat::DateTime {
                pattern: "strict_date_optional_time||epoch_millis".to_owned(),
                print_pattern: None,
                zone: "UTC".to_owned(),
                resolution: 1,
            },
        ];
        for format in &all {
            let bytes = round_trip(format);
            let name = format.name();
            assert_eq!(usize::from(bytes[0]), name.len());
            assert_eq!(&bytes[1..=name.len()], name.as_bytes());
        }
        assert_eq!(round_trip(&DocValueFormat::Raw), b"\x03raw");
        assert_eq!(
            round_trip(&DocValueFormat::Decimal("0".to_owned())),
            b"\x07decimal\x010"
        );
    }

    #[test]
    fn an_unknown_resolution_is_malformed() {
        let bytes = b"\x09date_time\x01x\x00\x03UTC\x02";
        assert_eq!(
            DocValueFormat::read(&mut Input::new(bytes)).unwrap_err(),
            Error::malformed("a doc value format", "an unknown date resolution")
        );
    }

    #[test]
    fn a_plugin_format_is_refused_by_name() {
        assert_eq!(
            DocValueFormat::read(&mut Input::new(b"\x05knn_x")).unwrap_err(),
            Error::unsupported("a doc value format", "knn_x")
        );
    }
}
