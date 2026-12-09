//! Which shards the keep is close to dropping for: the writer writes their
//! commits before it has to.

use super::{Kept, Limits, State, TailKeep, size};

/// A keep is pressed past this many quarters of a bound.
const PRESSED_QUARTERS: u64 = 3;

/// A shard whose kept records near a bound: a register write holding every
/// operation through `through` would bring it back under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pressed {
    /// The shard's index uuid.
    pub uuid: String,
    /// The shard number.
    pub shard: u32,
    /// The sequence number a commit must hold through.
    pub through: i64,
}

/// Three quarters of `bound`.
fn three_quarters(bound: u64) -> u64 {
    let whole = (bound / 4).saturating_mul(PRESSED_QUARTERS);
    whole.saturating_add((bound % 4).saturating_mul(PRESSED_QUARTERS) / 4)
}

/// The highest sequence number of the oldest records that must go for the
/// shard to keep at most `max_records` and `max_bytes`, and the bytes a
/// commit through it lets go of (every record at or below it): `None` when
/// it is within both.
fn need(kept: &Kept, max_records: u64, max_bytes: u64) -> Option<(i64, u64)> {
    let mut count = u64::try_from(kept.records.len()).unwrap_or(u64::MAX);
    let mut bytes = kept.bytes;
    if count <= max_records && bytes <= max_bytes {
        return None;
    }
    let mut through = i64::MIN;
    for record in &kept.records {
        if count <= max_records && bytes <= max_bytes {
            break;
        }
        through = through.max(record.seq_no());
        count = count.saturating_sub(1);
        bytes = bytes.saturating_sub(size(record));
    }
    Some((through, bytes_through(kept, through)))
}

/// The bytes of the shard's records at or below `through`: what a commit
/// through it lets go of.
fn bytes_through(kept: &Kept, through: i64) -> u64 {
    kept.records
        .iter()
        .filter(|record| record.seq_no() <= through)
        .fold(0_u64, |sum, record| sum.saturating_add(size(record)))
}

fn pressed(state: &State, limits: &Limits) -> Vec<Pressed> {
    let records = u64::try_from(limits.shard_records).unwrap_or(u64::MAX);
    let (max_records, max_bytes) = (three_quarters(records), three_quarters(limits.shard_bytes));
    let mut freed = 0_u64;
    // ALLOC: one entry a pressed shard, at most the shards kept, once a pass.
    let mut out: Vec<Pressed> = state
        .shards
        .iter()
        .filter_map(|((uuid, shard), kept)| {
            let (through, bytes) = need(kept, max_records, max_bytes)?;
            freed = freed.saturating_add(bytes);
            Some(Pressed {
                uuid: uuid.clone(),
                shard: *shard,
                through,
            })
        })
        .collect();
    let node_max = three_quarters(limits.node_bytes);
    // What the shards pressed by their own bounds let go of counts first.
    let mut left = state.bytes.saturating_sub(freed);
    if left <= node_max {
        return out;
    }
    // ALLOC: one entry a shard kept, once a pass while the node is pressed.
    // Sorting holds the keep's lock: once a pass, and only while pressed.
    let mut largest: Vec<_> = state
        .shards
        .iter()
        .filter(|(_, kept)| kept.bytes > 0)
        .collect();
    largest.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then_with(|| a.0.cmp(b.0)));
    for ((uuid, shard), kept) in largest {
        if left <= node_max {
            break;
        }
        let found = out
            .iter()
            .position(|p| p.uuid == *uuid && p.shard == *shard);
        // What this shard keeps beyond what its own pressure lets go of.
        let own = found.map_or(0, |at| {
            bytes_through(kept, out.get(at).map_or(i64::MIN, |p| p.through))
        });
        let rest = kept.bytes.saturating_sub(own);
        // Only as much of the last shard taken as brings the node under.
        let take = left.saturating_sub(node_max).min(rest);
        let keep_at_most = kept.bytes.saturating_sub(own.saturating_add(take));
        let Some((through, _)) = need(kept, u64::MAX, keep_at_most) else {
            continue;
        };
        left = left.saturating_sub(take);
        match found.and_then(|at| out.get_mut(at)) {
            Some(p) => p.through = p.through.max(through),
            None => out.push(Pressed {
                uuid: uuid.clone(),
                shard: *shard,
                through,
            }),
        }
    }
    out
}

impl TailKeep {
    /// The shards whose kept records or bytes exceed three quarters of the
    /// shard's bounds, each with what a commit must hold to bring it back
    /// under; and, while the node's kept bytes, less what those let go of,
    /// exceed three quarters of its bound, the shards keeping the most bytes,
    /// most first, each through as much of its oldest records as brings the
    /// node under. Read under one lock.
    pub fn pressed(&self) -> Vec<Pressed> {
        pressed(&self.lock(), &self.limits)
    }

    /// Whether the shard still keeps a record at or below `through`.
    pub fn holds_through(&self, uuid: &str, shard: u32, through: i64) -> bool {
        self.lock()
            .shards
            .get(&(uuid.to_owned(), shard))
            .is_some_and(|kept| kept.records.iter().any(|r| r.seq_no() <= through))
    }
}
