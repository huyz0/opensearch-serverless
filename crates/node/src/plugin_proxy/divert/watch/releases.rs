//! The releases a health check finds wrong from what the stock cluster
//! names: a release whose record says it is stuck or whose runner's claim
//! lapsed long ago, a release fence no live release of its name holds, and
//! a release mark no live release of its index set.
//!
//! Only the records the stock cluster's marks and fences name are read,
//! one read a name, so a check reads as many records as releases leave
//! traces in Java: no list, and nothing for a quiet cluster.

use std::collections::{BTreeMap, BTreeSet};

use super::java_fences::Fence;
use super::java_names::JavaIndex;
use super::pass::Look;

/// How long past its runner's claim a release with no runner is reported
/// stuck: a takeover is asked for by a caller, so a release whose runner
/// died stays until someone resumes it. The claim is on the runner's
/// clock, so the grace also covers the two clocks' skew.
pub(crate) const STUCK_GRACE_MILLIS: i64 = 10 * 60 * 1_000;

/// A release's record as a check reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Release {
    /// The release's id.
    pub id: String,
    /// The uuid of the index it releases.
    pub uuid: String,
    /// When its runner's claim runs out, on the runner's clock.
    pub expires_millis: i64,
    /// Whether its last run stopped short (`stuck` is set).
    pub stuck: bool,
}

/// What one check found of releases.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// Names whose release is stuck or whose claim lapsed past the grace.
    pub stuck: Vec<String>,
    /// Fence templates no live release of their name and uuid holds.
    pub fences: Vec<String>,
    /// Indices whose release mark no live release set.
    pub marks: Vec<String>,
    /// How many records the check read.
    pub reads: u64,
}

/// Checks the release marks `java` carries and the `fences` the stock
/// cluster holds at `now_millis`, with the records a pass already `read`:
/// each of those is judged, and the record of every other name a mark or
/// fence names is read once.
///
/// # Errors
///
/// A record could not be read.
pub(crate) fn check(
    java: &[JavaIndex],
    fences: &[Fence],
    (look, read): (&dyn Look, Vec<(String, Release)>),
    now_millis: i64,
) -> Result<Found, String> {
    let mut found = Found::default();
    // ALLOC: one record a name a pass read or a mark or fence names, few:
    // fences are bounded by the releases running, marks by those left
    // behind.
    let mut records: BTreeMap<String, Option<Release>> =
        read.into_iter().map(|(n, r)| (n, Some(r))).collect();
    // ALLOC: one name a mark or fence names.
    let named: BTreeSet<&str> = java
        .iter()
        .filter(|i| i.releasing())
        .map(|i| i.name.as_str())
        .chain(fences.iter().map(|f| f.name.as_str()))
        .collect();
    for name in named {
        if records.contains_key(name) {
            continue;
        }
        look.pace();
        found.reads = found.reads.saturating_add(1);
        records.insert(name.to_owned(), look.release(name)?);
    }
    for (name, record) in &records {
        if record.as_ref().is_some_and(|r| stuck(r, now_millis)) {
            found.stuck.push(name.clone());
        }
    }
    let live = |name: &str, (uuid, id): (&str, &str)| matches!(records.get(name), Some(Some(r)) if r.uuid == uuid && r.id == id);
    for index in java {
        let Some(mark) = &index.mark else { continue };
        if !mark.split_once(':').is_some_and(|of| live(&index.name, of)) {
            found.marks.push(index.name.clone());
        }
    }
    for fence in fences {
        if !live(&fence.name, (&fence.uuid, &fence.release)) {
            found.fences.push(fence.template.clone());
        }
    }
    Ok(found)
}

/// Whether `r` is stuck at `now_millis`: its last run stopped short and no
/// runner holds it now (a resumed run keeps the reason until its step
/// moves on, and is not stuck while its claim holds), or its claim ran out
/// more than [`STUCK_GRACE_MILLIS`] ago.
fn stuck(r: &Release, now_millis: i64) -> bool {
    let lapsed = now_millis > r.expires_millis;
    let long_lapsed = now_millis > r.expires_millis.saturating_add(STUCK_GRACE_MILLIS);
    (r.stuck && lapsed) || long_lapsed
}

#[cfg(test)]
#[path = "releases_tests.rs"]
mod tests;
