//! One health check over the stock cluster's indices: which names this
//! cluster's catalog also holds with no release recorded, and which hybrid
//! indices are still listed past their bound.
//!
//! The catalog is read only for a name not yet settled. A name is settled
//! once a read found the catalog without it at least [`SETTLE_MILLIS`] after the
//! stock cluster created it, by then a create here could no longer have
//! taken a route node's kept answer that the stock cluster lacked the name
//! (its window is seconds). A settled name stays so while the stock
//! cluster holds it under the same uuid, so a check reads the catalog for
//! the stock cluster's new indices and the names it warns of, not for
//! every index it holds; a node that starts checking settles every name
//! once.

use std::collections::HashMap;

use super::java_names::JavaIndex;
use super::releases::Release;

/// How long after the stock cluster creates an index a read that finds
/// this cluster without the name settles it: past a route node's kept
/// answer and the two clocks' skew.
pub(crate) const SETTLE_MILLIS: i64 = 10 * 60 * 1_000;

/// What a check reads of this cluster.
pub(crate) trait Look {
    /// Whether the catalog holds `name`, as an index or an alias: one read.
    ///
    /// # Errors
    ///
    /// The register could not be read.
    fn held(&self, name: &str) -> Result<bool, String>;

    /// The release of `name` recorded, if any: one read.
    ///
    /// # Errors
    ///
    /// The register could not be read.
    fn release(&self, name: &str) -> Result<Option<Release>, String>;

    /// Waits until the next catalog read is allowed.
    fn pace(&self);
}

/// The names a check settled, by name, with the uuid each was settled at.
#[derive(Debug, Default)]
pub(crate) struct Settled {
    uuids: HashMap<String, String>,
}

impl Settled {
    /// How many names are settled.
    pub(crate) fn len(&self) -> usize {
        self.uuids.len()
    }
}

/// What one check found.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Found {
    /// Names both homes hold, with no release recorded.
    pub shadowed: Vec<String>,
    /// Listed hybrid indices past their bound, no release marking them.
    pub placeholders: Vec<String>,
    /// Stock indices with a default pipeline, which may send a forwarded
    /// document to another index.
    pub pipelines: Vec<String>,
    /// The release records the check read, by name, so a release check
    /// reads none of them again.
    pub records: Vec<(String, Release)>,
    /// How many catalog and release reads the check made.
    pub reads: u64,
}

/// Checks `java`, the stock cluster's indices, at `now_millis`, warning of
/// a listed hybrid index created more than `bound_millis` before.
/// `settled` is what the last check settled, and becomes what this one did.
///
/// # Errors
///
/// A read of this cluster failing; `settled` is then left as it was.
pub(crate) fn check(
    java: &[JavaIndex],
    settled: &mut Settled,
    look: &dyn Look,
    (now_millis, bound_millis): (i64, i64),
) -> Result<Found, String> {
    let mut found = Found::default();
    // ALLOC: one entry a settled name, bounded by the stock cluster's
    // indices.
    let mut next = HashMap::with_capacity(settled.uuids.len());
    for index in java {
        let age = now_millis.saturating_sub(index.created_millis);
        if index.hybrid && !index.releasing() && age > bound_millis {
            found.placeholders.push(index.name.clone());
        }
        // A data stream's backing index takes the stream's writes, which
        // are forwarded; other dot names never are.
        if index.default_pipeline
            && (!index.name.starts_with('.') || index.name.starts_with(".ds-"))
        {
            found.pipelines.push(index.name.clone());
        }
        // Dot names are never this cluster's (the divert never sends them).
        if index.name.starts_with('.') {
            continue;
        }
        if settled.uuids.get(&index.name) == Some(&index.uuid) {
            next.insert(index.name.clone(), index.uuid.clone());
            continue;
        }
        look.pace();
        found.reads = found.reads.saturating_add(1);
        if look.held(&index.name)? {
            if index.releasing() {
                continue;
            }
            look.pace();
            found.reads = found.reads.saturating_add(1);
            match look.release(&index.name)? {
                Some(release) => found.records.push((index.name.clone(), release)),
                None => found.shadowed.push(index.name.clone()),
            }
        } else if age >= SETTLE_MILLIS {
            next.insert(index.name.clone(), index.uuid.clone());
        }
    }
    settled.uuids = next;
    Ok(found)
}

#[cfg(test)]
#[path = "pass_tests.rs"]
mod tests;
