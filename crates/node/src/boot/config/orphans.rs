//! `OSS_ORPHAN_SLICE_BUDGET` and `OSS_ORPHAN_SLICE_MS`: the janitor's
//! orphan slices, from their cluster settings' defaults.

use oss_janitor::settings::{ORPHAN_SLICE_BUDGET, ORPHAN_SLICE_INTERVAL_MILLIS};

/// The containers an orphan slice judges (0 is off) and the millis
/// between slices.
pub(super) fn read(or: &dyn Fn(&str, &str) -> String) -> Result<(usize, u64), String> {
    let budget = ORPHAN_SLICE_BUDGET
        .parse(&or(
            "OSS_ORPHAN_SLICE_BUDGET",
            &ORPHAN_SLICE_BUDGET.default().to_string(),
        ))
        .map_err(|e| format!("OSS_ORPHAN_SLICE_BUDGET: {e}"))?;
    let millis = ORPHAN_SLICE_INTERVAL_MILLIS
        .parse(&or(
            "OSS_ORPHAN_SLICE_MS",
            &ORPHAN_SLICE_INTERVAL_MILLIS.default().to_string(),
        ))
        .map_err(|e| format!("OSS_ORPHAN_SLICE_MS: {e}"))?;
    Ok((
        usize::try_from(budget).unwrap_or(0),
        u64::try_from(millis).unwrap_or(u64::MAX),
    ))
}
