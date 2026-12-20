//! Backup sets of a cluster's groups and the restore of one ([ADR 0910]):
//! the set manifest, the check that a set's snapshots tile the key space,
//! and the shifts a restored group is seeded with.
//!
//! The crate makes no object-store request: the node uploads and
//! downloads; this module decides what a set is and what a restore seeds.
//!
//! [ADR 0910]: ../../../docs/adr/0910-the-state-role-backs-up-its-groups-to-an-object-store.md

use std::collections::{BTreeMap, BTreeSet};

use crate::command::NodeId;
use crate::kv::Kv;
use crate::members::Members;
use crate::range::RangeState;
use crate::ranges::ROOT;
use crate::snapshot::Meta;

/// What a restored group's index and term are raised by: above anything
/// the lost cluster reached, so none of its voters can win against a
/// restored one and every change-feed token it handed out is too old.
pub const INDEX_SHIFT: u64 = 1 << 32;

/// What every restored register's generation is raised by: a holder of a
/// generation handed out after the backup never matches again.
/// Generations start below 2^62, leaving room for 2^22 restores below the
/// signed 64-bit range.
pub const GENERATION_SHIFT: u64 = 1 << 40;

const MAP_PREFIX: &str = "ranges/";
const TOMBSTONE: u64 = 0;
const HEADER: &str = "oss-state-backup-set 1";
/// The most groups one set names.
pub const MAX_GROUPS: usize = 4_096;

/// One group's snapshot in a set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The group.
    pub group: u64,
    /// The snapshot's index.
    pub index: u64,
    /// Its term.
    pub term: u64,
    /// The digest it records.
    pub digest: u64,
    /// The file's length.
    pub len: u64,
    /// CRC32 of the whole file.
    pub crc: u32,
    /// The object it was uploaded to, under the backup's prefix.
    pub key: String,
}

/// A backup set: one snapshot per group, written only when they tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Its sequence number.
    pub seq: u64,
    /// Its groups, ordered by id.
    pub groups: Vec<Entry>,
}

/// The object key of a group's snapshot: one per (group, index, term,
/// digest), so an upload repeated by another runner lands on the same key.
#[must_use]
pub fn object_key(group: u64, meta: &Meta) -> String {
    format!(
        "groups/{group:016x}/{:020}-{:020}-{:016x}",
        meta.index, meta.term, meta.digest
    )
}

/// The object key of set `seq`.
#[must_use]
pub fn set_key(seq: u64) -> String {
    format!("sets/{seq:020}")
}

/// The object key of the pointer to the newest set.
pub const LATEST_KEY: &str = "latest";

impl Manifest {
    /// The text form.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = format!("{HEADER}\nseq {}\n", self.seq);
        for e in &self.groups {
            out.push_str(&format!(
                "group {} {} {} {} {} {} {}\n",
                e.group, e.index, e.term, e.digest, e.len, e.crc, e.key
            ));
        }
        out.into_bytes()
    }

    /// Reads the text form back; `None` for anything else, a group named
    /// twice, no group 1, or a key other than [`object_key`] of its entry.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.strip_suffix('\n')?.split('\n');
        if lines.next()? != HEADER {
            return None;
        }
        let seq = lines.next()?.strip_prefix("seq ")?.parse().ok()?;
        let mut groups = Vec::new();
        let mut seen = BTreeSet::new();
        for line in lines {
            let mut f = line.strip_prefix("group ")?.split(' ');
            let mut num = || f.next()?.parse::<u64>().ok();
            let (group, index, term, digest, len) = (num()?, num()?, num()?, num()?, num()?);
            let crc = u32::try_from(num()?).ok()?;
            let key = f.next()?.to_owned();
            let named = Meta {
                index,
                term,
                digest,
                members: Members::default(),
            };
            if f.next().is_some()
                || key != object_key(group, &named)
                || !seen.insert(group)
                || groups.len() >= MAX_GROUPS
            {
                return None;
            }
            groups.push(Entry {
                group,
                index,
                term,
                digest,
                len,
                crc,
                key,
            });
        }
        seen.contains(&ROOT).then_some(Self { seq, groups })
    }
}

/// The range map a root group's registers hold: start -> group, without
/// tombstones.
#[must_use]
pub fn root_map(root: &Kv) -> BTreeMap<String, u64> {
    root.iter()
        .filter_map(|(key, _, value)| {
            let start = key.strip_prefix(MAP_PREFIX)?;
            let id = u64::from_le_bytes(value.try_into().ok()?);
            (id != TOMBSTONE).then(|| (start.to_owned(), id))
        })
        .collect()
}

/// The data groups `map` names; with no map yet, `first`, which serves
/// every key until the first split.
#[must_use]
pub fn named(map: &BTreeMap<String, u64>, first: u64) -> Vec<u64> {
    if map.is_empty() {
        return vec![first];
    }
    map.values().copied().filter(|g| *g != ROOT).collect()
}

/// Why a round's snapshots do not make a set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gap {
    /// The root names a group the round has no snapshot of.
    Missing(u64),
    /// A group's bounds are not the root's for it.
    Bounds(u64),
    /// A group has a split in progress.
    Splitting(u64),
}

/// Whether `ranges` (group -> bounds, data groups only) tile the key space
/// exactly as `map` says: every mapped group present with bounds
/// `[start, next start)` (the last open-ended) and no split pending.
/// With no map at all (no range was ever mapped), group `first` serves
/// every key: it must be present, and every group unbounded. Groups a map
/// does not name are returned, and the caller leaves them out; every other
/// gap fails the round.
///
/// # Errors
/// The first gap that fails the round.
pub fn tiles(
    map: &BTreeMap<String, u64>,
    first: u64,
    ranges: &BTreeMap<u64, RangeState>,
) -> Result<Vec<u64>, Gap> {
    if map.is_empty() {
        // No range was ever mapped: the first range serves everything
        // with no bounds yet, and nothing has split.
        if let Some((g, _)) = ranges
            .iter()
            .find(|(_, r)| r.bounded || r.pending.is_some())
        {
            return Err(Gap::Bounds(*g));
        }
        if !ranges.contains_key(&first) {
            return Err(Gap::Missing(first));
        }
        return Ok(ranges.keys().copied().filter(|g| *g != first).collect());
    }
    let starts: Vec<(&String, &u64)> = map.iter().collect();
    for (i, (start, group)) in starts.iter().enumerate() {
        let Some(r) = ranges.get(group) else {
            return Err(Gap::Missing(**group));
        };
        if r.pending.is_some() {
            return Err(Gap::Splitting(**group));
        }
        let end = starts.get(i.saturating_add(1)).map(|(s, _)| (*s).clone());
        if !r.bounded || &r.start != *start || r.end != end {
            return Err(Gap::Bounds(**group));
        }
    }
    let named: BTreeSet<u64> = map.values().copied().collect();
    Ok(ranges
        .keys()
        .copied()
        .filter(|g| !named.contains(g))
        .collect())
}

/// The configuration a restored group starts with: the new `voters`; every
/// id the lost group ever held stays held (ids are never reused), and those
/// not among the new voters are removed, so a surviving old replica with
/// such an id is ignored.
#[must_use]
pub fn restored_members(old: &Members, voters: &[NodeId]) -> Members {
    let voters: BTreeSet<NodeId> = voters.iter().copied().collect();
    let mut ever = old.ever.clone();
    ever.extend(voters.iter().copied());
    let removed = ever.difference(&voters).copied().collect();
    Members {
        voters,
        learners: BTreeSet::new(),
        names: BTreeMap::new(),
        ever,
        removed,
    }
}

/// The header a restored group is seeded with, from the backed-up one:
/// index and term raised by [`INDEX_SHIFT`], the digest kept, the new
/// voters. `None` if the shift would overflow.
#[must_use]
pub fn restored_meta(old: &Meta, voters: &[NodeId]) -> Option<Meta> {
    Some(Meta {
        index: old.index.checked_add(INDEX_SHIFT)?,
        term: old.term.checked_add(INDEX_SHIFT)?,
        digest: old.digest,
        members: restored_members(&old.members, voters),
    })
}

/// Moves a restored group's bounds epoch to its seed index: epochs are log
/// indices, and a reader comparing them must see the restored bounds as
/// newer than any it held before the loss.
pub fn restore_epoch(kv: &mut Kv, index: u64) {
    let mut range = kv.range_for_snapshot();
    if range.bounded {
        range.epoch = index;
        kv.set_range(range);
    }
}

#[cfg(test)]
#[path = "backup_tests.rs"]
mod tests;
