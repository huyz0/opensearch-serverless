//! The anomaly detection timings read from the environment.

/// What a detector's checkpoints and slots are timed by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// `serverless.ad.checkpoint_interval_ms`: the least time between two checkpoints of a detector.
    pub checkpoint_interval_ms: i64,
    /// `serverless.ad.max_skew_ms`: the most two nodes' clocks may differ.
    pub max_skew_ms: i64,
    /// `serverless.ad.visibility_lag_ms`: how long a written document takes to be searchable.
    pub visibility_lag_ms: i64,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            checkpoint_interval_ms: 600_000,
            max_skew_ms: 5_000,
            visibility_lag_ms: 2_000,
        }
    }
}

/// Reads each bound in its range.
pub(super) fn read(
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<Bounds, String> {
    let ms = |key: &str, default: &str, low: u64, high: u64| -> Result<i64, String> {
        Ok(i64::try_from(bounded(key, default, low, high)?).unwrap_or(i64::MAX))
    };
    Ok(Bounds {
        checkpoint_interval_ms: ms("OSS_AD_CHECKPOINT_INTERVAL_MS", "600000", 1_000, 86_400_000)?,
        max_skew_ms: ms("OSS_AD_MAX_SKEW_MS", "5000", 0, 60_000)?,
        visibility_lag_ms: ms("OSS_AD_VISIBILITY_LAG_MS", "2000", 0, 60_000)?,
    })
}
