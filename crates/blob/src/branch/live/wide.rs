//! Reverse revision first, then journal. One ordered LIST finds the
//! newest slot of every journal represented on that page.
use super::*;

/// Independent conditional publication streams in the wide layout.
pub const WIDE: usize = 4096;
const GROUP: usize = 128;
const PAGES: usize = 24;
pub(super) const MARKER: &str = "striped-v1:4096";

/// Immutable storage placement for a source, independent of live leases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Partitions {
    /// Original one-prefix-per-journal layout.
    Standard,
    /// Interleaved journals sharing discovery requests.
    Wide,
}
impl Partitions {
    /// Physical publication stream for a logical shard.
    pub fn partition(self, index: &str, shard: u32) -> u16 {
        match self {
            Self::Standard => u16::from(super::partition(index, shard)),
            Self::Wide => {
                let hash = crate::murmur3(&[index])
                    .cast_unsigned()
                    .wrapping_add(shard.wrapping_mul(0x9e37_79b9));
                let [a, b, _, _] = hash.to_le_bytes();
                u16::from_le_bytes([a, b]) & 4095
            }
        }
    }
}

pub(super) fn prefix(base: &str, lane: usize) -> String {
    // ALLOC: source prefix and fixed-width group number.
    format!("{base}live-journal-v2/w{:02}/", lane / GROUP)
}
pub(super) fn slot(prefix: &str, lane: usize, rev: u64) -> String {
    // ALLOC: one physical key with fixed-width suffix.
    format!(
        "{prefix}{:020}-{:03}",
        u64::MAX.saturating_sub(rev),
        lane % GROUP
    )
}

fn parse(prefix: &str, key: &str) -> BlobResult<(usize, u64)> {
    let (r, i) = key
        .strip_prefix(prefix)
        .and_then(|k| k.split_once('-'))
        .ok_or(BAD)?;
    let lane: usize = i.parse().map_err(|_| BAD)?;
    let rev = u64::MAX.saturating_sub(r.parse().map_err(|_| BAD)?);
    if r.len() != 20
        || i.len() != 3
        || lane >= GROUP
        || rev == 0
        || !i.bytes().chain(r.bytes()).all(|b| b.is_ascii_digit())
    {
        return Err(BAD);
    }
    Ok((lane, rev))
}

// Slots form a contiguous permanent prefix even after compaction.
// Search only this lane on takeover, regardless of its peers' history.
fn probe(
    store: &dyn BlobStore,
    prefix: &str,
    lane: usize,
    mut lo: u64,
    mut hi: u64,
) -> BlobResult<u64> {
    let mut step = 1u64;
    while lo < hi {
        let n = lo.saturating_add(step).min(hi);
        if store.head(&slot(prefix, lane, n))?.is_none() {
            hi = n.saturating_sub(1);
            break;
        }
        lo = n;
        step = step.saturating_mul(2);
    }
    while lo < hi {
        let mid = lo.midpoint(hi).saturating_add(1);
        if store.head(&slot(prefix, lane, mid))?.is_some() {
            lo = mid
        } else {
            hi = mid.saturating_sub(1)
        }
    }
    Ok(lo)
}

impl Catalog {
    pub(super) fn probe_tip(&self) -> BlobResult<u64> {
        let tip = self.tip.load(Ordering::Acquire);
        probe(&*self.backing, &self.journal, self.lane, tip, u64::MAX)
    }
}

// A short single-journal history fits in one authoritative page. Use
// the full discovery path whenever the page cannot prove exclusivity.
pub(super) fn sole(store: &dyn BlobStore, base: &str, lane: usize) -> BlobResult<bool> {
    // ALLOC: bounded layout and group prefixes.
    let all = format!("{base}live-journal-v2/w");
    let group = prefix(base, lane);
    let mut only = true;
    // LIST: certify absence of every other physical journal after sampling.
    let page = store.list_prefix(&all, None, 1000, &mut |key, _| {
        only &= parse(&group, key).is_ok_and(|(i, _)| i == lane % GROUP);
    })?;
    Ok(only && page.keys != 0 && !page.truncated)
}

pub(super) fn discover(store: &dyn BlobStore, base: &str) -> BlobResult<Vec<u64>> {
    scan(store, base, None, false)
}

// Only an occupied successor matters for a sampled cut. Discovering the
// exact tip of a quiet journal behind a hot one would waste probes.
pub(super) fn unproven(
    store: &dyn BlobStore,
    base: &str,
    before: &[u64],
    first: &[u64],
) -> BlobResult<Vec<usize>> {
    let tips = scan(store, base, Some((before, first)), false)?;
    // ALLOC: at most one unresolved position per fixed journal.
    let mut changed = Vec::new();
    for (i, n) in tips.into_iter().enumerate() {
        if n < before[i] {
            return Err(BlobError::Conflict);
        }
        if n > before[i] {
            changed.push(i)
        }
    }
    Ok(changed)
}

// A quiet journal can be hidden behind many pages of a busy one.
// Check the sampled slot and its successor independently. A stale
// sample is just a miss and cannot justify advancing the cut.
fn confirm(store: &dyn BlobStore, p: &str, lane: usize, n: u64, upper: u64) -> BlobResult<bool> {
    if n > upper || (n != 0 && store.head(&slot(p, lane, n))?.is_none()) {
        return Ok(false);
    }
    Ok(n == upper
        || store
            .head(&slot(p, lane, n.checked_add(1).ok_or(BAD)?))?
            .is_none())
}

pub(super) fn scan(
    store: &dyn BlobStore,
    base: &str,
    proof: Option<(&[u64], &[u64])>,
    exact: bool,
) -> BlobResult<Vec<u64>> {
    // ALLOC: fixed 32 KiB independent of index and writer counts.
    let mut tips = vec![0; WIDE];
    for (group, chunk) in tips.chunks_mut(GROUP).enumerate() {
        let start = group.saturating_mul(GROUP);
        let mut seen = [false; GROUP];
        let mut remaining = GROUP;
        if let Some((before, first)) = proof {
            for (i, done) in seen.iter_mut().enumerate() {
                let j = start.saturating_add(i);
                if before[j].checked_add(1) == Some(first[j]) {
                    *done = true;
                    chunk[i] = before[j];
                    remaining = remaining.saturating_sub(1);
                }
            }
            if remaining == 0 {
                continue;
            }
        }
        let p = prefix(base, start);
        // ALLOC: two bounded physical keys reused across pages.
        let mut after = String::new();
        let mut last = String::new();
        let mut upper = u64::MAX;
        let mut checked = false;
        for page in 0..PAGES {
            let mut bad = false;
            // LIST: one reverse-ordered page samples up to 128 independent journals.
            let result = store.list_prefix(
                &p,
                (!after.is_empty()).then_some(after.as_str()),
                1000,
                &mut |key, _| {
                    let Ok((i, n)) = parse(&p, key) else {
                        bad = true;
                        return;
                    };
                    if !seen[i] {
                        seen[i] = true;
                        chunk[i] = n;
                        remaining = remaining.saturating_sub(1);
                    }
                    upper = n;
                    last.clear();
                    last.push_str(key);
                },
            )?;
            if bad || (result.truncated && result.keys == 0) {
                return Err(BAD);
            }
            if remaining == 0 || !result.truncated {
                break;
            }
            std::mem::swap(&mut last, &mut after);
            if let Some((before, _)) = proof
                && !exact
            {
                // Once the page cursor passes L+1, that slot was absent
                // after the pivot. A later insertion cannot change the cut.
                for (i, done) in seen.iter_mut().enumerate() {
                    if *done {
                        continue;
                    }
                    let low = before[start.saturating_add(i)];
                    if upper <= low {
                        *done = true;
                        chunk[i] = low;
                        remaining = remaining.saturating_sub(1);
                    }
                }
                if remaining == 0 {
                    break;
                }
                if page == PAGES - 1 || remaining == 1 {
                    for (i, done) in seen.iter().enumerate() {
                        if *done {
                            continue;
                        }
                        let low = before[start.saturating_add(i)];
                        let next = low.checked_add(1).ok_or(BAD)?;
                        chunk[i] = if store.head(&slot(&p, i, next))?.is_some() {
                            next
                        } else {
                            low
                        };
                    }
                    break;
                }
            } else if remaining == 1
                && !std::mem::replace(&mut checked, true)
                && let Some((before, _)) = proof
                && let Some(i) = seen.iter().position(|done| !done)
                && confirm(store, &p, i, before[start.saturating_add(i)], upper)?
            {
                chunk[i] = before[start.saturating_add(i)];
                break;
            } else if page == PAGES - 1 {
                // Avoid following an arbitrarily long hot stream. Missing
                // lanes cannot have been ahead of the last key when sampled.
                for (i, n) in chunk.iter_mut().enumerate() {
                    if *n == 0 {
                        *n = probe(store, &p, i, 0, upper)?;
                    }
                }
            }
        }
    }
    Ok(tips)
}

impl LiveStore {
    pub(super) fn wide_snapshot(&self) -> BlobResult<Vec<u64>> {
        // Each component is observed at some instant during a sweep.
        // Equal monotone vectors prove a common cut between sweeps.
        let sweep = || discover(&*self.catalog.backing, self.base());
        let mut prev = sweep()?;
        for _ in 0..8 {
            let next = sweep()?;
            if prev == next {
                return Ok(next);
            }
            prev = next;
        }
        Err(BlobError::Conflict)
    }
}
