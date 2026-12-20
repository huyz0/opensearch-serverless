//! Stock OpenSearch's recovery settings, read from the cluster register to
//! tune EBS mode's copies (docs/specs/ebs-settings, S-a-ii). They are not in
//! the node's settings registry, which holds `serverless.` keys only; they
//! are checked here, as stock checks them, when they are set.
//!
//! - `indices.recovery.max_bytes_per_sec`: the pace of a reader's own local
//!   copies, 128mb when unset (stock's default is 40mb).
//! - `indices.replication.max_bytes_per_sec`: the pace of the copies a
//!   holder keeps for writers and drains; `-1` (the default) takes the
//!   recovery rate.
//! - `cluster.routing.allocation.node_concurrent_outgoing_recoveries`: the
//!   shards a drain asks about at once; unset, it takes
//!   `cluster.routing.allocation.node_concurrent_recoveries`, as stock's
//!   does, and 8 when neither is set (stock's is 2).
//! - `cluster.routing.allocation.unassigned.node_left.delayed_timeout`: the
//!   grace after a lost holder's lease runs out before its holdings record
//!   is repaired (docs/specs/ebs-repair), 1m as stock's. Stock's index-level
//!   `index.unassigned.node_left.delayed_timeout` lengthens it for that
//!   index's shards in a repair walk (docs/specs/ebs-repair-walk).
//!
//! A recovery rate of 0 or `-1` paces nothing, as stock's does.

use oss_types::settings::Source;

/// The reader's own copies' rate.
pub const RECOVERY_RATE: &str = "indices.recovery.max_bytes_per_sec";

/// The holder's copies' rate.
pub const REPLICATION_RATE: &str = "indices.replication.max_bytes_per_sec";

/// A drain's shards at once.
pub const OUTGOING: &str = "cluster.routing.allocation.node_concurrent_outgoing_recoveries";

/// What [`OUTGOING`] takes when unset.
pub const RECOVERIES: &str = "cluster.routing.allocation.node_concurrent_recoveries";

/// The repair's grace after a holder's lease runs out.
pub const NODE_LEFT_DELAYED: &str =
    "cluster.routing.allocation.unassigned.node_left.delayed_timeout";

/// Every key read here.
pub const KEYS: &[&str] = &[
    RECOVERY_RATE,
    REPLICATION_RATE,
    OUTGOING,
    RECOVERIES,
    NODE_LEFT_DELAYED,
];

/// The repair's grace when the register names none: stock's 1m.
pub const DEFAULT_NODE_LEFT_DELAYED_MILLIS: u64 = 60_000;

/// The repair's grace `source` names, milliseconds; stock's default for a
/// value it refuses.
#[cfg(feature = "reader")]
#[must_use]
pub fn node_left_delayed_millis(source: &dyn Source) -> u64 {
    source
        .value(NODE_LEFT_DELAYED)
        .and_then(|v| crate::time_value::time_millis(NODE_LEFT_DELAYED, v).ok())
        .unwrap_or(DEFAULT_NODE_LEFT_DELAYED_MILLIS)
}

/// The recovery rate when the register names none: the measured local copy
/// rate, 128 MiB/s.
pub const DEFAULT_RECOVERY: u64 = 128 << 20;

/// A drain's shards at once when the register names none.
pub const DEFAULT_OUTGOING: usize = 8;

/// The most shards a drain asks about at once.
pub const MAX_OUTGOING: usize = 64;

/// What the register says, each value it refuses taking its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tuning {
    /// The reader's own copies' rate, bytes a second; 0 paces nothing.
    pub recovery: u64,
    /// The holder's copies' rate; 0 paces nothing.
    pub replication: u64,
    /// A drain's shards at once, 1 to [`MAX_OUTGOING`].
    pub outgoing: usize,
}

impl Tuning {
    /// The tuning `source` names.
    #[must_use]
    pub fn read(source: &dyn Source) -> Self {
        let rate = |key| source.value(key).and_then(|v| bytes(key, v).ok());
        // Stock's limiter is off at 0 or below.
        let recovery =
            rate(RECOVERY_RATE).map_or(DEFAULT_RECOVERY, |n| u64::try_from(n).unwrap_or(0));
        let replication = rate(REPLICATION_RATE)
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(recovery);
        let shards = |key| source.value(key).and_then(|v| count(key, v).ok());
        let outgoing = shards(OUTGOING)
            .or_else(|| shards(RECOVERIES))
            .map_or(DEFAULT_OUTGOING, |n| n.clamp(1, MAX_OUTGOING));
        Self {
            recovery,
            replication,
            outgoing,
        }
    }
}

/// The refusal of `value` for `key`, in stock's words; `None` for a value
/// stock takes, a removal, and a key not read here.
#[must_use]
pub fn refusal(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    match key {
        RECOVERY_RATE => bytes(key, value).err(),
        REPLICATION_RATE => bytes(key, value).err(),
        OUTGOING | RECOVERIES => count(key, value).err(),
        #[cfg(any(feature = "reader", feature = "writer"))]
        NODE_LEFT_DELAYED => crate::time_value::time_millis(key, value).err().map(|e| {
            e.as_exception().map_or_else(
                || format!("bad time value for [{key}]"),
                |x| x.reason().to_owned(),
            )
        }),
        _ => None,
    }
}

/// A whole number from 0 to `i32::MAX`, as stock's
/// `Setting.parseInt(s, 0, key)` reads it: no spaces, no sign but `-`.
fn count(key: &str, value: &str) -> Result<usize, String> {
    let n: i32 = value
        .parse()
        .map_err(|_| format!("Failed to parse value [{value}] for setting [{key}]"))?;
    if n < 0 {
        return Err(format!(
            "Failed to parse value [{n}] for setting [{key}] must be >= 0"
        ));
    }
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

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
    use std::collections::BTreeMap;

    use super::*;

    fn register(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    // docs/specs/ebs-repair AC-5
    #[test]
    fn the_repair_grace_is_stocks_cluster_node_left_timeout() {
        assert_eq!(node_left_delayed_millis(&register(&[])), 60_000);
        let set = register(&[(NODE_LEFT_DELAYED, "5s")]);
        assert_eq!(node_left_delayed_millis(&set), 5_000);
        assert_eq!(
            node_left_delayed_millis(&register(&[(NODE_LEFT_DELAYED, "0")])),
            0
        );
        let refused = refusal(NODE_LEFT_DELAYED, Some("soon")).expect("refused");
        assert!(refused.contains("as a time value"), "{refused}");
        assert_eq!(refusal(NODE_LEFT_DELAYED, Some("2m")), None);
    }

    // docs/specs/ebs-settings AC-6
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
            assert_eq!(bytes(RECOVERY_RATE, text), Ok(n), "{text}");
        }
        for bad in ["40", "fast", "1.5", "-2mb", "mb", "NaNgb"] {
            let err = bytes(RECOVERY_RATE, bad).expect_err(bad);
            assert!(err.contains("unit is missing or unrecognized"), "{err}");
        }
    }

    // docs/specs/ebs-settings AC-6
    #[test]
    fn the_tuning_takes_its_defaults_and_follows_the_register() {
        assert_eq!(
            Tuning::read(&register(&[])),
            Tuning {
                recovery: 128 << 20,
                replication: 128 << 20,
                outgoing: 8
            }
        );
        let set = Tuning::read(&register(&[
            (RECOVERY_RATE, "40mb"),
            (REPLICATION_RATE, "-1"),
            (OUTGOING, "2"),
        ]));
        assert_eq!(
            set,
            Tuning {
                recovery: 40 << 20,
                replication: 40 << 20,
                outgoing: 2
            },
            "replication -1 takes the recovery rate"
        );
        let own = Tuning::read(&register(&[(REPLICATION_RATE, "1gb"), (OUTGOING, "0")]));
        assert_eq!((own.replication, own.outgoing), (1 << 30, 1), "0 asks one");
        let bad = Tuning::read(&register(&[(RECOVERY_RATE, "fast"), (OUTGOING, "x")]));
        assert_eq!((bad.recovery, bad.outgoing), (128 << 20, 8));
        assert_eq!(Tuning::read(&register(&[(OUTGOING, "999")])).outgoing, 64);
        let off = Tuning::read(&register(&[(RECOVERY_RATE, "-1")]));
        assert_eq!((off.recovery, off.replication), (0, 0), "-1 is stock's off");
        let both = [(RECOVERIES, "3"), (OUTGOING, "5")];
        assert_eq!(Tuning::read(&register(&both)).outgoing, 5, "outgoing first");
        assert_eq!(
            Tuning::read(&register(&both[..1])).outgoing,
            3,
            "then recoveries"
        );
    }

    #[test]
    fn a_value_stock_refuses_is_refused_and_other_keys_pass() {
        assert!(refusal(RECOVERY_RATE, Some("fast")).is_some());
        assert!(refusal(OUTGOING, Some("-1")).is_some());
        assert!(
            refusal(OUTGOING, Some("2147483648")).is_some(),
            "past an int"
        );
        assert!(refusal(RECOVERIES, Some(" 2")).is_some(), "spaces");
        assert_eq!(refusal(OUTGOING, Some("2147483647")), None);
        assert_eq!(refusal(REPLICATION_RATE, Some("-1")), None);
        assert_eq!(refusal(RECOVERY_RATE, None), None);
        assert_eq!(refusal("indices.other", Some("x")), None);
    }
}
