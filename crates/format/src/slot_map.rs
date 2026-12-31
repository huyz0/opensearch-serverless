//! Which of several serverless clusters behind one endpoint holds a name.
//!
//! A name's tenant key ([`tenant_key`]) hashes into one of [`SLOTS`] slots
//! ([`slot_of`]); a [`SlotMap`], the value of the cluster setting
//! [`SLOTS_KEY`], gives each slot an owning cluster and, while the slot
//! moves, a target. Every cluster holds the same map, written alike by an
//! operator or a tool, and [`judge()`] refuses a write that would break the
//! rules every cluster relies on. [`Origins`] ([`ORIGINS_KEY`]) gives each
//! cluster id the origin its route nodes answer at; [`SELF_KEY`] names the
//! cluster a register belongs to.
//!
//! A moving range may be frozen (`<owner>><target>!`), the step a move
//! takes before it ends: [`judge()`] lets a move end at its target only
//! from there. A frozen slot takes no creates, as any moving one.
//!
//! A range whose owner changed carries the time it was gained
//! (`@<millis>`), so every node, a booted one too, withholds creates there
//! for a pause ([`SlotMap::gate`]): a create already sent to the old owner
//! cannot land after the new owner created the same name.
//!
//! Pure parsing and lookup: no I/O, and a lookup allocates nothing.

mod judge;
mod origins;

pub use judge::{ClusterValues, judge};
pub use origins::{MAX_CLUSTERS, Origins};

/// The cluster setting holding the slot map.
pub const SLOTS_KEY: &str = "serverless.clusters.slots";
/// The cluster setting holding each cluster's origin.
pub const ORIGINS_KEY: &str = "serverless.clusters.origins";
/// The cluster setting naming the cluster a register belongs to.
pub const SELF_KEY: &str = "serverless.clusters.self";

/// The slots a tenant key hashes into: a format constant, the same in
/// every cluster and never changed, so a map read anywhere means the same.
pub const SLOTS: u16 = 16_384;
/// The most ranges a map holds.
pub const MAX_RANGES: usize = 1_024;
/// The longest separator, in bytes.
pub const MAX_SEPARATOR_BYTES: usize = 8;
/// The highest epoch: 2^53, so it reads the same as a JSON number.
pub const MAX_EPOCH: u64 = 9_007_199_254_740_992;
/// The longest cluster id, in bytes.
pub const MAX_CLUSTER_ID_BYTES: usize = 32;

/// The last slot.
const LAST_SLOT: u16 = 16_383;
const _: () = assert!(SLOTS.is_power_of_two() && LAST_SLOT == SLOTS - 1);
/// The prefix of a data stream's backing index.
const BACKING_PREFIX: &str = ".ds-";

/// Where a slot lives: the cluster that owns it and, while it moves, the
/// cluster it moves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement<'a> {
    /// The cluster that owns the slot.
    pub owner: &'a str,
    /// The cluster the slot moves to, while it moves.
    pub target: Option<&'a str>,
    /// When the owner gained the slot, in milliseconds since the epoch,
    /// while the map still says.
    pub gained_ms: Option<u64>,
    /// The move is frozen, the step before it ends at its target.
    pub frozen: bool,
}

/// Whether a name may be created by the cluster asking, by [`SlotMap::gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate<'a> {
    /// The asking cluster owns the name's slot and may create it.
    Here,
    /// Another cluster owns the slot.
    Elsewhere(&'a str),
    /// The slot moves: no cluster creates in it until the move ends.
    Moving,
    /// The asking cluster gained the slot within the pause: creates wait
    /// until `until_ms`.
    Paused {
        /// Milliseconds since the epoch when creates may start.
        until_ms: u64,
    },
}

/// One run of slots with one placement; `owner` and `target` index
/// [`SlotMap::clusters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    lo: u16,
    hi: u16,
    owner: u8,
    target: Option<u8>,
    gained: Option<u64>,
    frozen: bool,
}

/// A parsed slot map: `<epoch>;<separator>;<range>;<range>...`, each range
/// `<lo>-<hi>=<owner>`, `<lo>-<hi>=<owner>><target>` or, frozen,
/// `<lo>-<hi>=<owner>><target>!`, any followed by `@<gained millis>`,
/// covering every slot in order exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotMap {
    epoch: u64,
    separator: String,
    ranges: Vec<Range>,
    clusters: Vec<String>,
}

impl SlotMap {
    /// `text` read as a slot map.
    ///
    /// # Errors
    ///
    /// The first rule `text` breaks, in words.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parts = text.split(';');
        let epoch = parse_epoch(parts.next().unwrap_or_default())?;
        let separator = parts
            .next()
            .ok_or_else(|| String::from("a slot map is <epoch>;<separator>;<ranges>"))?;
        check_separator(separator)?;
        // ALLOC: one entry a range and a cluster, at most MAX_RANGES and MAX_CLUSTERS.
        let mut ranges: Vec<Range> = Vec::new();
        let mut clusters: Vec<String> = Vec::new();
        let mut next: u32 = 0;
        for part in parts {
            if ranges.len() == MAX_RANGES {
                // ALLOC: error path; the refusal's words.
                return Err(format!("a slot map holds at most {MAX_RANGES} ranges"));
            }
            let range = parse_range(part, &mut clusters)?;
            if u32::from(range.lo) != next {
                // ALLOC: error path; the refusal's words.
                return Err(format!(
                    "range [{part}] must start at slot {next}: ranges cover every slot once, in order"
                ));
            }
            next = u32::from(range.hi).saturating_add(1);
            ranges.push(range);
        }
        if next != u32::from(SLOTS) {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "the ranges end before slot {LAST_SLOT}: they must cover slots 0 to {LAST_SLOT}"
            ));
        }
        Ok(Self {
            epoch,
            // ALLOC: one copy of a value read, bounded by the setting.
            separator: separator.to_owned(),
            ranges,
            clusters,
        })
    }

    /// The map's epoch, raised by every change.
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The separator that ends a tenant key; empty, a name is its own key.
    pub fn separator(&self) -> &str {
        &self.separator
    }

    /// Every cluster the map names, owners and targets, once each.
    pub fn clusters(&self) -> impl Iterator<Item = &str> {
        self.clusters.iter().map(String::as_str)
    }

    /// Where `slot` lives; `None` past the last slot.
    pub fn place(&self, slot: u16) -> Option<Placement<'_>> {
        let at = self.ranges.partition_point(|r| r.hi < slot);
        let range = self.ranges.get(at).filter(|r| r.lo <= slot)?;
        Some(Placement {
            owner: self.cluster(range.owner),
            target: range.target.map(|t| self.cluster(t)),
            gained_ms: range.gained,
            frozen: range.frozen,
        })
    }

    /// Whether cluster `this` may create index `name` at `now_ms`: only in
    /// a slot it owns, that does not move, and that it did not gain within
    /// `pause_ms`.
    pub fn gate(&self, name: &str, this: &str, now_ms: u64, pause_ms: u64) -> Gate<'_> {
        let at = self.place_name(name);
        if at.owner != this {
            return if at.target == Some(this) {
                Gate::Moving
            } else {
                Gate::Elsewhere(at.owner)
            };
        }
        if at.target.is_some() {
            return Gate::Moving;
        }
        match at.gained_ms.map(|g| g.saturating_add(pause_ms)) {
            Some(until_ms) if now_ms < until_ms => Gate::Paused { until_ms },
            _ => Gate::Here,
        }
    }

    /// The latest gained time the map holds.
    pub(crate) fn latest_gained(&self) -> Option<u64> {
        self.ranges.iter().filter_map(|r| r.gained).max()
    }

    /// Where the tenant of index `name` lives: a map covers every slot.
    pub fn place_name(&self, name: &str) -> Placement<'_> {
        self.place(slot_of(tenant_key(name, &self.separator)))
            .unwrap_or(Placement {
                owner: self.cluster(0),
                target: None,
                gained_ms: None,
                frozen: false,
            })
    }

    fn cluster(&self, at: u8) -> &str {
        self.clusters
            .get(usize::from(at))
            .map_or("", String::as_str)
    }
}

/// The tenant key of index `name`: a data stream's backing index
/// (`.ds-<stream>-<generation>`) is first cut to its stream; then
/// the part before the first `separator`, when that part is not empty,
/// otherwise the whole name.
pub fn tenant_key<'a>(name: &'a str, separator: &str) -> &'a str {
    let name = name
        .strip_prefix(BACKING_PREFIX)
        .and_then(|rest| rest.rsplit_once('-'))
        .filter(|(_, generation)| {
            !generation.is_empty() && generation.bytes().all(|b| b.is_ascii_digit())
        })
        .map(|(stream, _generation)| stream)
        .filter(|stream| !stream.is_empty())
        .unwrap_or(name);
    if separator.is_empty() {
        return name;
    }
    match name.split_once(separator) {
        Some((key, _)) if !key.is_empty() => key,
        _ => name,
    }
}

/// The slot of tenant key `key`: FNV-1a (64 bits) of its UTF-8 bytes,
/// modulo [`SLOTS`].
pub fn slot_of(key: &str) -> u16 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // SLOTS is a power of two, so the mask is the remainder.
    u16::try_from(hash & u64::from(LAST_SLOT)).unwrap_or(0)
}

/// Checks that `id` is a cluster id: 1 to [`MAX_CLUSTER_ID_BYTES`] of
/// `a-z0-9-`.
///
/// # Errors
///
/// Why it is not, in words.
pub fn check_cluster_id(id: &str) -> Result<(), String> {
    let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if id.is_empty() || id.len() > MAX_CLUSTER_ID_BYTES || !id.chars().all(good) {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "[{id}] is not a cluster id: 1 to {MAX_CLUSTER_ID_BYTES} of a-z, 0-9 and -"
        ));
    }
    Ok(())
}

pub(crate) fn parse_epoch(text: &str) -> Result<u64, String> {
    let epoch = text
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse::<u64>().ok())
        .flatten()
        .filter(|e| (1..=MAX_EPOCH).contains(e));
    // ALLOC: error path; the refusal's words.
    epoch.ok_or_else(|| format!("epoch [{text}] must be a whole number from 1 to {MAX_EPOCH}"))
}

pub(crate) fn check_separator(text: &str) -> Result<(), String> {
    if text.len() > MAX_SEPARATOR_BYTES || !text.chars().all(|c| "-_.~".contains(c)) {
        // ALLOC: error path; the refusal's words.
        return Err(format!(
            "separator [{text}] must be empty or 1 to {MAX_SEPARATOR_BYTES} of - _ . ~"
        ));
    }
    Ok(())
}

fn parse_range(text: &str, clusters: &mut Vec<String>) -> Result<Range, String> {
    let shape =
        // ALLOC: error path; the refusal's words.
        || format!("range [{text}] must read <lo>-<hi>=<owner>, <lo>-<hi>=<owner>><target> or <lo>-<hi>=<owner>><target>!, any with @<gained millis>");
    let (span, place) = text.split_once('=').ok_or_else(shape)?;
    let (place, gained) = match place.split_once('@') {
        Some((place, millis)) => (place, Some(parse_millis(millis, text)?)),
        None => (place, None),
    };
    let (lo, hi) = span.split_once('-').ok_or_else(shape)?;
    let slot = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u16>().ok())
            .flatten()
            .filter(|n| *n < SLOTS)
    };
    let (lo, hi) = match (slot(lo), slot(hi)) {
        (Some(lo), Some(hi)) if lo <= hi => (lo, hi),
        _ => {
            // ALLOC: error path; the refusal's words.
            return Err(format!(
                "range [{text}] must name slots lo <= hi, each below {SLOTS}"
            ));
        }
    };
    let (owner, target) = match place.split_once('>') {
        Some((owner, target)) => (owner, Some(target)),
        None => (place, None),
    };
    let (target, frozen) = match target.map(|t| t.strip_suffix('!')) {
        Some(Some(target)) => (Some(target), true),
        _ => (target, false),
    };
    if target == Some(owner) {
        // ALLOC: error path; the refusal's words.
        return Err(format!("range [{text}] moves to the cluster that owns it"));
    }
    let owner = intern(owner, clusters)?;
    let target = target.map(|t| intern(t, clusters)).transpose()?;
    Ok(Range {
        lo,
        hi,
        owner,
        target,
        gained,
        frozen,
    })
}

/// A gained time: a whole number of milliseconds up to [`MAX_EPOCH`].
fn parse_millis(text: &str, range: &str) -> Result<u64, String> {
    text.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse::<u64>().ok())
        .flatten()
        .filter(|m| *m <= MAX_EPOCH)
        // ALLOC: error path; the refusal's words.
        .ok_or_else(|| {
            format!(
                "range [{range}]: gained time [{text}] must be whole milliseconds up to {MAX_EPOCH}"
            )
        })
}

fn intern(id: &str, clusters: &mut Vec<String>) -> Result<u8, String> {
    check_cluster_id(id)?;
    let at = match clusters.iter().position(|c| c == id) {
        Some(at) => at,
        None => {
            let at_end = clusters.len();
            if at_end == MAX_CLUSTERS {
                // ALLOC: error path; the refusal's words.
                return Err(format!("a slot map names at most {MAX_CLUSTERS} clusters"));
            }
            // ALLOC: one copy of a value read, bounded by the setting.
            clusters.push(id.to_owned());
            at_end
        }
    };
    // ALLOC: error path; the refusal's words.
    u8::try_from(at).map_err(|_| format!("a slot map names at most {MAX_CLUSTERS} clusters"))
}

#[cfg(test)]
mod tests;
