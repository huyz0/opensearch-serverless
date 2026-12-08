//! A holder's disk class (docs/specs/ebs-disk-weights): how full its disk is
//! against stock OpenSearch's disk watermarks, read from the cluster
//! register, advertised in its lease and used to steer new holder picks.
//!
//! - `cluster.routing.allocation.disk.watermark.low`, `.high` and
//!   `.flood_stage` (85%, 90%, 95% when unset): a used share (`85%` or the
//!   ratio `0.85`) or, as stock allows, the free bytes left (`50gb`). All
//!   three take one kind, in order.
//! - `cluster.routing.allocation.disk.threshold_enabled` (true): false
//!   classes every disk `Ok`.
//!
//! The class is the worst of the filesystem's use and the share of the
//! local copies' bounds that pins take (the evictable reader cache does not
//! count). It worsens at once and improves only after [`TO_IMPROVE`] reads
//! in a row below the next mark down, so a disk near a mark does not flap.

#[cfg(feature = "reader")]
#[path = "disk_shed.rs"]
pub mod shed;

use oss_format::DiskClass;
use oss_types::settings::Source;

/// The low watermark: past it a node is `Low`, shown only.
pub const LOW: &str = "cluster.routing.allocation.disk.watermark.low";

/// The high watermark: past it a node is asked last for new copies.
pub const HIGH: &str = "cluster.routing.allocation.disk.watermark.high";

/// The flood-stage watermark: past it a node is asked for no new copy.
pub const FLOOD: &str = "cluster.routing.allocation.disk.watermark.flood_stage";

/// Whether the watermarks apply.
pub const ENABLED: &str = "cluster.routing.allocation.disk.threshold_enabled";

/// Every key read here.
pub const KEYS: &[&str] = &[LOW, HIGH, FLOOD, ENABLED];

/// Reads in a row below the next mark down before a class improves.
pub const TO_IMPROVE: u8 = 2;

/// One watermark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mark {
    /// Past it when at least this share is used, a percentage.
    Used(f64),
    /// Past it when at most this many bytes are free.
    Free(u64),
}

/// The three watermarks and their switch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Marks {
    /// The low watermark.
    pub low: Mark,
    /// The high watermark.
    pub high: Mark,
    /// The flood-stage watermark.
    pub flood: Mark,
    /// Whether they apply.
    pub enabled: bool,
}

impl Default for Marks {
    fn default() -> Self {
        Self {
            low: Mark::Used(85.0),
            high: Mark::Used(90.0),
            flood: Mark::Used(95.0),
            enabled: true,
        }
    }
}

impl Marks {
    /// The watermarks `source` names; stock's defaults where a value is
    /// refused or the three are not in order.
    #[must_use]
    pub fn read(source: &dyn Source) -> Self {
        let defaults = Self::default();
        let enabled = source
            .value(ENABLED)
            .and_then(|v| boolean(ENABLED, v).ok())
            .unwrap_or(true);
        let mark = |key, default| source.value(key).map_or(Ok(default), |v| mark(key, v));
        match (
            mark(LOW, defaults.low),
            mark(HIGH, defaults.high),
            mark(FLOOD, defaults.flood),
        ) {
            (Ok(low), Ok(high), Ok(flood)) if ordered(low, high, flood).is_ok() => Self {
                low,
                high,
                flood,
                enabled,
            },
            _ => Self {
                enabled,
                ..defaults
            },
        }
    }
}

/// The refusal of `value` for `key`, in stock's words; `None` for a value
/// stock takes, a removal, and a key not read here.
#[must_use]
pub fn refusal(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    match key {
        LOW | HIGH | FLOOD => mark(key, value).err(),
        ENABLED => boolean(key, value).err(),
        _ => None,
    }
}

/// Checks the watermarks of a register as an update leaves it: one kind,
/// in order (a used share rising, free bytes falling).
///
/// # Errors
///
/// Why the three do not go together.
pub fn check(source: &dyn Source) -> Result<(), String> {
    let defaults = Marks::default();
    let mark = |key, default| source.value(key).map_or(Ok(default), |v| mark(key, v));
    ordered(
        mark(LOW, defaults.low)?,
        mark(HIGH, defaults.high)?,
        mark(FLOOD, defaults.flood)?,
    )
}

/// Whether an update names a watermark.
#[must_use]
pub fn names_mark(key: &str) -> bool {
    matches!(key, LOW | HIGH | FLOOD)
}

fn ordered(low: Mark, high: Mark, flood: Mark) -> Result<(), String> {
    let pair = |a: Mark, b: Mark, a_name: &str, b_name: &str| match (a, b) {
        #[allow(clippy::float_arithmetic)]
        (Mark::Used(x), Mark::Used(y)) if x > y => Err(format!(
            "{a_name} disk watermark [{}] more than {b_name} disk watermark [{}]",
            shown(a),
            shown(b)
        )),
        (Mark::Free(x), Mark::Free(y)) if x < y => Err(format!(
            "{a_name} disk watermark [{}] less than {b_name} disk watermark [{}]",
            shown(a),
            shown(b)
        )),
        (Mark::Used(_), Mark::Free(_)) | (Mark::Free(_), Mark::Used(_)) => Err(format!(
            "unable to consistently parse [{LOW}={}], [{HIGH}={}], and [{FLOOD}={}] as percentage or bytes",
            shown(low),
            shown(high),
            shown(flood)
        )),
        _ => Ok(()),
    };
    pair(low, high, "low", "high")?;
    pair(high, flood, "high", "flood stage")
}

fn shown(mark: Mark) -> String {
    match mark {
        Mark::Used(p) => format!("{p}%"),
        Mark::Free(b) => format!("{b}b"),
    }
}

/// A watermark as stock reads it: a percentage or ratio of use, else a
/// byte size of free space.
fn mark(key: &str, value: &str) -> Result<Mark, String> {
    let text = value.trim();
    if let Some(percent) = text.strip_suffix('%') {
        return match percent.trim().parse::<f64>() {
            Ok(p) if (0.0..=100.0).contains(&p) => Ok(Mark::Used(p)),
            _ => Err(format!(
                "failed to parse [{key}] value [{value}] as percentage: it must be between 0 and 100"
            )),
        };
    }
    if let Ok(ratio) = text.parse::<f64>()
        && (0.0..=1.0).contains(&ratio)
    {
        #[allow(clippy::float_arithmetic)]
        // ARITH: a ratio in [0, 1] times 100.
        return Ok(Mark::Used(ratio * 100.0));
    }
    crate::copy_tuning::bytes(key, value)
        .ok()
        .and_then(|n| u64::try_from(n).ok())
        .map(Mark::Free)
        .ok_or_else(|| {
            format!("failed to parse setting [{key}] with value [{value}] as a percentage, ratio or size in bytes")
        })
}

fn boolean(_key: &str, value: &str) -> Result<bool, String> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "Failed to parse value [{value}] as only [true] or [false] are allowed."
        )),
    }
}

/// What a node measures of its disk.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Use {
    /// The filesystem's free and total bytes, when readable.
    pub fs: Option<(u64, u64)>,
    /// The largest share, 0 to 1, of the local copies' bounds that pins take.
    pub pinned: f64,
    /// The reader cache's bytes on disk, which eviction frees: counted as
    /// free space, not used.
    pub evictable: u64,
}

/// The class `measured` is in under `marks`, before any hysteresis.
#[must_use]
pub fn raw(measured: Use, marks: Marks) -> DiskClass {
    if !marks.enabled {
        return DiskClass::Ok;
    }
    let fs = measured
        .fs
        .filter(|(_, total)| *total > 0)
        .map(|(free, total)| (free.saturating_add(measured.evictable).min(total), total));
    #[allow(clippy::cast_precision_loss, clippy::float_arithmetic)]
    // ARITH: shares of finite byte counts, as f64.
    let used_percent =
        fs.map(|(free, total)| (total.saturating_sub(free)) as f64 * 100.0 / total as f64);
    #[allow(clippy::float_arithmetic)]
    // ARITH: a share in [0, 1] times 100.
    let pinned_percent = measured.pinned.clamp(0.0, 1.0) * 100.0;
    // Pins are a share: byte watermarks leave them stock's percentages.
    let past = |mark: Mark, default_percent: f64| {
        let (by_fs, share) = match (mark, fs, used_percent) {
            (Mark::Used(p), _, Some(used)) => (used >= p, p),
            (Mark::Used(p), _, None) => (false, p),
            (Mark::Free(b), Some((free, _)), _) => (free < b, default_percent),
            (Mark::Free(_), None, _) => (false, default_percent),
        };
        by_fs || pinned_percent >= share
    };
    if past(marks.flood, 95.0) {
        DiskClass::Flood
    } else if past(marks.high, 90.0) {
        DiskClass::High
    } else if past(marks.low, 85.0) {
        DiskClass::Low
    } else {
        DiskClass::Ok
    }
}

/// A node's class over successive reads: worse at once, better only after
/// [`TO_IMPROVE`] reads in a row below the next mark down (below low to
/// leave `High`, below high to leave `Flood`, below low to leave `Low`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hysteresis {
    class: DiskClass,
    below: u8,
}

impl Hysteresis {
    /// The class advertised.
    #[must_use]
    pub const fn class(&self) -> DiskClass {
        self.class
    }

    /// The class after one more read, `raw` before hysteresis.
    pub fn next(&mut self, raw: DiskClass) -> DiskClass {
        if raw >= self.class {
            self.class = raw;
            self.below = 0;
            return self.class;
        }
        let steps = rank(self.class).saturating_sub(rank(raw));
        let improves = steps >= 2 || self.class == DiskClass::Low;
        if !improves {
            self.below = 0;
            return self.class;
        }
        self.below = self.below.saturating_add(1);
        if self.below >= TO_IMPROVE {
            self.class = raw;
            self.below = 0;
        }
        self.class
    }
}

/// A node's class kept across settings reads: each read measures, applies
/// the hysteresis and returns what the lease should say. A read that would
/// count towards an improvement counts only `gap` after the last one that
/// did, so rereads a settings hint triggers do not cut the debounce short.
#[derive(Debug)]
pub struct Watch {
    gap: std::time::Duration,
    state: std::sync::Mutex<(Hysteresis, Option<std::time::Instant>)>,
}

impl Watch {
    /// A watch counting improving reads at most once a `gap` (the settings
    /// poll interval).
    #[must_use]
    pub fn new(gap: std::time::Duration) -> Self {
        Self {
            gap,
            state: std::sync::Mutex::new((Hysteresis::default(), None)),
        }
    }

    /// The class after measuring `used` under `marks` at `now`.
    pub fn observe(&self, used: Use, marks: Marks, now: std::time::Instant) -> DiskClass {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (hysteresis, last) = &mut *state;
        let raw = raw(used, marks);
        if raw < hysteresis.class() {
            let early = last.is_some_and(|at| now.saturating_duration_since(at) < self.gap);
            if early {
                return hysteresis.class();
            }
            *last = Some(now);
        }
        hysteresis.next(raw)
    }
}

const fn rank(class: DiskClass) -> u8 {
    match class {
        DiskClass::Ok => 0,
        DiskClass::Low => 1,
        DiskClass::High => 2,
        DiskClass::Flood => 3,
    }
}

#[cfg(test)]
#[path = "disk_class_tests.rs"]
mod tests;
