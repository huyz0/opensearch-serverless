//! `DiskThresholdSettings`: the disk watermarks, as percentages of used
//! disk or as free bytes, and the switches around them.
//!
//! Ported from `DiskThresholdSettings.java`, `RatioValue.parseRatioValue`
//! and `ByteSizeValue.parseBytesSizeValue` at 3.10.0.

use oss_stock_cluster_state::wire::settings::Settings;

use crate::error::AllocationError;

const ENABLED: &str = "cluster.routing.allocation.disk.threshold_enabled";
const SINGLE_NODE: &str = "cluster.routing.allocation.disk.watermark.enable_for_single_data_node";
pub(crate) const LOW: &str = "cluster.routing.allocation.disk.watermark.low";
pub(crate) const HIGH: &str = "cluster.routing.allocation.disk.watermark.high";
const FLOOD: &str = "cluster.routing.allocation.disk.watermark.flood_stage";
const RELOCATIONS: &str = "cluster.routing.allocation.disk.include_relocations";

/// What the disk decider reads once a round: its settings, the data
/// nodes and the average usage standing in for a node with none.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DiskRound {
    pub settings: DiskSettings,
    pub data_nodes: usize,
    /// `getAvgTotalBytes` and `getAvgFreeByte`.
    pub averages: (i64, i64),
}

/// The watermarks a round reads.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DiskSettings {
    pub enabled: bool,
    pub single_node: bool,
    pub include_relocations: bool,
    /// `getFreeDiskThresholdLow`: 100 less the low watermark's percent.
    pub free_percent_low: f64,
    pub free_percent_high: f64,
    /// `getFreeBytesThresholdLow`: the low watermark as free bytes.
    pub free_bytes_low: i64,
    pub free_bytes_high: i64,
}

impl DiskSettings {
    /// Reads the settings, refusing a watermark that is neither a ratio
    /// nor a size, or watermarks out of order, as Java's validators do.
    pub(crate) fn read(settings: &Settings) -> Result<Self, AllocationError> {
        let low = watermark(settings, LOW, "85%")?;
        let high = watermark(settings, HIGH, "90%")?;
        let flood = watermark(settings, FLOOD, "95%")?;
        validate(low, high, flood)?;
        Ok(Self {
            enabled: boolean(settings, ENABLED, true)?,
            single_node: boolean(settings, SINGLE_NODE, false)?,
            include_relocations: boolean(settings, RELOCATIONS, true)?,
            free_percent_low: 100.0 - ratio(low).unwrap_or(100.0),
            free_percent_high: 100.0 - ratio(high).unwrap_or(100.0),
            free_bytes_low: bytes(low, LOW).unwrap_or(0),
            free_bytes_high: bytes(high, HIGH).unwrap_or(0),
        })
    }
}

/// `Setting.boolSetting`: only `true` or `false`.
fn boolean(settings: &Settings, key: &str, default: bool) -> Result<bool, AllocationError> {
    match settings.get(key) {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(AllocationError::setting(
            key,
            format!("Failed to parse value [{other}] as only [true] or [false] are allowed."),
        )),
    }
}

/// `validWatermarkSetting`: a ratio, else a size.
fn watermark<'s>(
    settings: &'s Settings,
    key: &str,
    default: &'s str,
) -> Result<&'s str, AllocationError> {
    let value = settings.get(key).unwrap_or(default);
    if ratio(value).is_ok() {
        return Ok(value);
    }
    bytes(value, key)
        .map(|_| value)
        .map_err(|message| AllocationError::setting(key, message))
}

/// `validate` of the three watermarks together: all percentages rising,
/// else all sizes falling.
fn validate(low: &str, high: &str, flood: &str) -> Result<(), AllocationError> {
    if let (Ok(l), Ok(h), Ok(f)) = (ratio(low), ratio(high), ratio(flood)) {
        if l > h {
            return Err(AllocationError::setting(
                LOW,
                format!("low disk watermark [{low}] more than high disk watermark [{high}]"),
            ));
        }
        if h > f {
            return Err(AllocationError::setting(
                HIGH,
                format!(
                    "high disk watermark [{high}] more than flood stage disk watermark [{flood}]"
                ),
            ));
        }
        return Ok(());
    }
    let (Ok(l), Ok(h), Ok(f)) = (bytes(low, LOW), bytes(high, HIGH), bytes(flood, FLOOD)) else {
        return Err(AllocationError::setting(
            LOW,
            format!(
                "unable to consistently parse [{LOW}={low}], [{HIGH}={high}], and [{FLOOD}={flood}] as percentage or bytes"
            ),
        ));
    };
    if l < h {
        return Err(AllocationError::setting(
            LOW,
            format!("low disk watermark [{low}] less than high disk watermark [{high}]"),
        ));
    }
    if h < f {
        return Err(AllocationError::setting(
            HIGH,
            format!("high disk watermark [{high}] less than flood stage disk watermark [{flood}]"),
        ));
    }
    Ok(())
}

/// `RatioValue.parseRatioValue(...).getAsPercent()`.
pub(crate) fn ratio(value: &str) -> Result<f64, ()> {
    if let Some(percent) = value.strip_suffix('%') {
        let percent = java_double(percent).ok_or(())?;
        // Java's check lets NaN through.
        if percent < 0.0 || percent > 100.0 {
            return Err(());
        }
        return Ok(percent.abs());
    }
    let ratio = java_double(value).ok_or(())?;
    if ratio < 0.0 || ratio > 1.0 {
        return Err(());
    }
    Ok(100.0 * ratio.abs())
}

/// `Double.parseDouble`: blanks (anything up to a space) around it,
/// `NaN` and `Infinity` with a sign, or a decimal number with an optional
/// `d`/`f` suffix. Hex floats are not read (no watermark takes one).
fn java_double(value: &str) -> Option<f64> {
    let t = value.trim_matches(|c: char| c <= ' ');
    match t {
        "NaN" | "+NaN" | "-NaN" => return Some(f64::NAN),
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    let t = t.strip_suffix(['d', 'D', 'f', 'F']).unwrap_or(t);
    if t.is_empty()
        || t.contains(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
    {
        return None;
    }
    t.parse().ok()
}

/// `ByteSizeValue.parseBytesSizeValue(value, key).getBytes()`, with
/// Java's message when it fails.
pub(crate) fn bytes(value: &str, key: &str) -> Result<i64, String> {
    let lower = value.to_lowercase();
    let lower = lower.trim_matches(|c: char| c <= ' ');
    let units: [(&str, u32); 10] = [
        ("k", 1),
        ("kb", 1),
        ("m", 2),
        ("mb", 2),
        ("g", 3),
        ("gb", 3),
        ("t", 4),
        ("tb", 4),
        ("p", 5),
        ("pb", 5),
    ];
    let failed =
        || format!("failed to parse setting [{key}] with value [{value}] as a size in bytes");
    for (suffix, power) in units {
        if let Some(number) = lower.strip_suffix(suffix) {
            let number = number.trim_matches(|c: char| c <= ' ');
            let Ok(n) = number.parse::<i64>() else {
                return Err(if java_double(number).is_some() {
                    format!(
                        "Failed to parse bytes value [{value}]. Fractional bytes values have been deprecated since Legacy 6.2. Use non-fractional bytes values instead: found for setting [{key}]"
                    )
                } else {
                    format!("failed to parse [{value}]")
                });
            };
            return sized(n, 1024i64.pow(power)).ok_or_else(failed);
        }
    }
    if let Some(number) = lower.strip_suffix('b') {
        // Java parses this one outside its own handler: a bad number is
        // `Setting.get`'s message, a negative one the constructor's.
        let n = number
            .trim_matches(|c: char| c <= ' ')
            .parse::<i64>()
            .map_err(|_| format!("Failed to parse value [{value}] for setting [{key}]"))?;
        if n < -1 {
            return Err(format!("Values less than -1 bytes are not supported: {n}b"));
        }
        return Ok(n);
    }
    match lower {
        "-1" => Ok(-1),
        "0" => Ok(0),
        _ => Err(format!(
            "failed to parse setting [{key}] with value [{value}] as a size in bytes: unit is missing or unrecognized"
        )),
    }
}

/// `new ByteSizeValue(size, unit)` for a unit above bytes: nothing
/// negative (-1 only in bytes), nothing past `Long.MAX_VALUE` bytes.
fn sized(n: i64, unit: i64) -> Option<i64> {
    if n < 0 {
        return None;
    }
    n.checked_mul(unit)
}

#[cfg(test)]
mod tests {
    use oss_stock_cluster_state::wire::settings::SettingValue;

    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Settings {
        let mut s = Settings::default();
        for (k, v) in pairs {
            s.0.insert((*k).into(), SettingValue::String((*v).into()));
        }
        s
    }

    #[test]
    fn defaults_are_percentages_of_used_disk() {
        let d = DiskSettings::read(&Settings::default()).unwrap();
        assert!(d.enabled && !d.single_node && d.include_relocations);
        assert!((d.free_percent_low - 15.0).abs() < 1e-9);
        assert!((d.free_percent_high - 10.0).abs() < 1e-9);
        assert_eq!((d.free_bytes_low, d.free_bytes_high), (0, 0));
    }

    #[test]
    fn sizes_are_free_bytes_and_percentages_ratios() {
        let d =
            DiskSettings::read(&with(&[(LOW, "10gb"), (HIGH, "5g"), (FLOOD, "1024mb")])).unwrap();
        assert_eq!((d.free_bytes_low, d.free_bytes_high), (10 << 30, 5 << 30));
        assert!((d.free_percent_low).abs() < 1e-9);
        let d = DiskSettings::read(&with(&[(LOW, "0.5"), (HIGH, "0.6"), (FLOOD, "0.6")])).unwrap();
        assert!((d.free_percent_low - 50.0).abs() < 1e-9);
        assert!((d.free_percent_high - 40.0).abs() < 1e-9);
    }

    #[test]
    fn watermarks_on_each_other_and_the_ends_of_their_ranges_are_taken() {
        let d = DiskSettings::read(&with(&[(LOW, "90%"), (HIGH, "90%"), (FLOOD, "90%")])).unwrap();
        assert!((d.free_percent_low - 10.0).abs() < 1e-9);
        let d = DiskSettings::read(&with(&[(LOW, "1kb"), (HIGH, "1kb"), (FLOOD, "0kb")])).unwrap();
        assert_eq!((d.free_bytes_low, d.free_bytes_high), (1024, 1024));
        let d = DiskSettings::read(&with(&[(LOW, "0kb"), (HIGH, "0kb"), (FLOOD, "0kb")])).unwrap();
        assert_eq!((d.free_bytes_low, d.free_bytes_high), (0, 0));
        assert_eq!(ratio("0%"), Ok(0.0));
        assert_eq!(ratio("100%"), Ok(100.0));
        assert_eq!(ratio("0"), Ok(0.0));
        assert_eq!(ratio("1"), Ok(100.0));
        assert_eq!(java_double(" Infinity\t"), Some(f64::INFINITY));
        assert_eq!(java_double("+Infinity"), Some(f64::INFINITY));
        assert_eq!(java_double("-Infinity"), Some(f64::NEG_INFINITY));
        assert!(java_double("-NaN").is_some_and(f64::is_nan));
        assert_eq!(java_double("1e2d"), Some(100.0));
    }

    #[test]
    fn watermarks_out_of_order_or_unparsable_are_refused() {
        let refused =
            |pairs: &[(&str, &str)]| DiskSettings::read(&with(pairs)).unwrap_err().to_string();
        assert!(refused(&[(LOW, "95%")]).contains("low disk watermark [95%] more than high"));
        assert!(refused(&[(FLOOD, "89%")]).contains("high disk watermark [90%] more than flood"));
        assert!(refused(&[(LOW, "1gb"), (HIGH, "2gb"), (FLOOD, "0b")]).contains("less than high"));
        assert!(
            refused(&[(LOW, "3gb"), (HIGH, "2gb"), (FLOOD, "4gb")]).contains("less than flood")
        );
        assert!(refused(&[(LOW, "1gb")]).contains("unable to consistently parse"));
        assert!(refused(&[(LOW, "lots")]).contains("unit is missing or unrecognized"));
        assert!(refused(&[(LOW, "1.5gb")]).contains("Fractional bytes values"));
        assert!(refused(&[(LOW, "xgb")]).contains("failed to parse [xgb]"));
        let low_key = "Failed to parse value [xb] for setting [cluster.routing.allocation.disk.watermark.low]";
        assert!(refused(&[(LOW, "xb")]).contains(low_key));
        assert!(
            refused(&[(LOW, "-2b")]).contains("Values less than -1 bytes are not supported: -2b")
        );
        assert!(refused(&[(LOW, "-1kb")]).contains("as a size in bytes"));
        assert!(refused(&[(LOW, "9000000pb")]).contains("as a size in bytes"));
        assert!(refused(&[(ENABLED, "yes")]).contains("only [true] or [false]"));
        assert!(refused(&[(LOW, "101%")]).contains("unit is missing"));
    }

    #[test]
    fn ratios_and_sizes_read_as_java_reads_them() {
        assert_eq!(ratio("1.0"), Ok(100.0));
        assert_eq!(ratio(" 50d%"), Ok(50.0));
        assert_eq!(ratio("1.5"), Err(()));
        assert_eq!(ratio("-0.1"), Err(()));
        assert!(ratio("NaN").unwrap().is_nan());
        assert_eq!(ratio("Infinity%"), Err(()));
        assert_eq!(ratio("-Infinity"), Err(()));
        assert_eq!(ratio("5ff"), Err(()));
        assert_eq!(ratio("NaNd"), Err(()));
        assert_eq!(ratio("Infinityf%"), Err(()));
        assert_eq!(ratio("0.5f"), Ok(50.0));
        assert_eq!(ratio("+Infinity"), Err(()));
        assert_eq!(ratio("%"), Err(()));
        assert_eq!(bytes("-1", "k"), Ok(-1));
        assert_eq!(bytes("0", "k"), Ok(0));
        assert_eq!(bytes(" 2 KB ", "k"), Ok(2048));
        assert_eq!(bytes("3t", "k"), Ok(3 << 40));
        assert_eq!(bytes("1p", "k"), Ok(1 << 50));
        assert_eq!(bytes("-1b", "k"), Ok(-1));
    }
}
