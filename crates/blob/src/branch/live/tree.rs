//! Each publication stores the new leaf and all changed Patricia nodes.
//! A sibling revision denotes the subtree below the referring split bit.
//! Traversal ignores the older record's path above that split.
use super::*;
use crate::store::MAX_KEY_BYTES;
use std::collections::BTreeMap;

const FIXED: usize = 52;

// This prefix survives compaction. Bind the predecessor and operation id
// to their slot so a damaged GC link cannot redirect a deletion.
pub(super) fn link(rev: u64, prev: u64, id: [u8; 16]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(&prev.to_be_bytes());
    bytes[8..24].copy_from_slice(&id);
    let digest = Sha256::new()
        .chain_update(rev.to_be_bytes())
        .chain_update(&bytes[..24])
        .finalize();
    bytes[24..].copy_from_slice(&digest[..8]);
    bytes
}

pub(super) fn decode_link(rev: u64, bytes: [u8; 32]) -> BlobResult<(u64, [u8; 16])> {
    let prev = u64::from_be_bytes(bytes[..8].try_into().map_err(|_| BAD)?);
    let id = bytes[8..24].try_into().map_err(|_| BAD)?;
    if prev >= rev || link(rev, prev, id) != bytes {
        return Err(BAD);
    }
    Ok((prev, id))
}

const MAX_HEADER: usize = FIXED + 16 + MAX_KEY_BYTES * 81;
pub(super) const DELETED: u64 = u64::MAX;

#[derive(Default)]
pub(super) struct Cache {
    // Keep one frequently read descriptor even when a busy manifest
    // journal evicts its old revision from the write path cache.
    descriptor: Option<(u64, Arc<Record>, oss_mem::Reservation)>,
    pub budget: Option<oss_mem::MemoryBudget>,
    pub packs: Option<Arc<packs::Packs>>,
    bytes: usize,
    limit: usize,
    records: BTreeMap<u64, Arc<Record>>,
}
impl Cache {
    pub fn new(width: usize) -> Self {
        Self {
            limit: (16usize << 20).checked_div(width).unwrap_or_default(),
            ..Self::default()
        }
    }
    // A full compaction can reuse this exact immutable link once. Evict
    // before writing so a cursor rewind rechecks the physical slot.
    pub fn take_link(&mut self, rev: u64) -> Option<(u64, [u8; 16], bool)> {
        let r = self.records.remove(&rev)?;
        self.bytes = self.bytes.saturating_sub(r.cost());
        Some((r.prev, r.id, false))
    }
    pub fn retained(&self, base: &str, rev: u64) -> bool {
        self.records.get(&rev).is_some_and(|r| r.retain(base))
    }
    pub fn previous(&self, rev: u64) -> Option<u64> {
        self.records.get(&rev).map(|r| r.prev)
    }
    pub fn remember(&mut self, rev: u64, r: Arc<Record>) {
        if self.records.contains_key(&rev) {
            return;
        }
        let cost = r.cost();
        while self.records.len() >= 1024 || self.bytes.saturating_add(cost) > self.limit {
            let Some((_, old)) = self.records.pop_first() else {
                return;
            };
            self.bytes = self.bytes.saturating_sub(old.cost());
        }
        self.bytes = self.bytes.saturating_add(cost);
        self.records.insert(rev, r);
    }
}

pub(super) struct Record {
    pub locations: Option<Box<versioned::Locations>>,
    pub stamp: Option<u64>,
    pub key: String,
    pub prev: u64,
    pub id: [u8; 16],
    pub generation: u64,
    pub len: u64,
    pub path: Vec<(u16, u64)>,
}

fn bit(k: &str, i: u16) -> bool {
    k.as_bytes().get(usize::from(i) >> 3).copied().unwrap_or(0) & (128 >> (i & 7)) != 0
}

fn difference(a: &str, b: &str) -> u16 {
    for i in 0..a.len().max(b.len()) {
        let diff =
            a.as_bytes().get(i).copied().unwrap_or(0) ^ b.as_bytes().get(i).copied().unwrap_or(0);
        if diff != 0 {
            return u16::try_from(
                i.saturating_mul(8)
                    .saturating_add(diff.leading_zeros() as usize),
            )
            .unwrap_or(u16::MAX);
        }
    }
    u16::MAX
}

fn take<const N: usize>(bytes: &mut &[u8]) -> BlobResult<[u8; N]> {
    bytes.split_off(..N).ok_or(BAD)?.try_into().map_err(|_| BAD)
}

impl Record {
    fn cost(&self) -> usize {
        size_of::<Self>()
            .saturating_add(self.locations.as_ref().map_or(0, |v| v.cost()))
            .saturating_add(self.key.capacity())
            .saturating_add(self.path.capacity().saturating_mul(size_of::<(u16, u64)>()))
    }
    pub fn without_value(&self, rev: u64) -> BlobResult<Vec<u8>> {
        let mut header = self.encode(rev)?;
        header[32..40].copy_from_slice(&DELETED.to_be_bytes());
        header[40..48].fill(0);
        Ok(header)
    }
    pub fn offset(&self) -> u64 {
        FIXED
            .saturating_add(self.locations.as_ref().map_or(0, |v| v.extra))
            .saturating_add(if self.stamp.is_some() { 16 } else { 0 })
            .saturating_add(self.key.len())
            .saturating_add(self.path.len().saturating_mul(10)) as u64
    }
    pub fn encode(&self, rev: u64) -> BlobResult<Vec<u8>> {
        // ALLOC: at most MAX_HEADER bytes, independent of the payload.
        let mut buf = Vec::with_capacity(usize::try_from(self.offset()).map_err(|_| BAD)?);
        buf.extend(link(rev, self.prev, self.id));
        for n in [self.generation, self.len] {
            buf.extend(n.to_be_bytes())
        }
        for n in [self.key.len(), self.path.len()] {
            buf.extend(u16::try_from(n).map_err(|_| BAD)?.to_be_bytes())
        }
        if let Some(t) = self.stamp {
            buf.extend(t.to_be_bytes());
            buf.extend(logical::checksum(rev, self.id, t));
        }
        buf.extend(self.key.as_bytes());
        for (split, other) in &self.path {
            buf.extend(split.to_be_bytes());
            buf.extend(other.to_be_bytes());
        }
        Ok(buf)
    }
    pub fn retain(&self, base: &str) -> bool {
        if self.generation == 0
            || self.generation == DELETED
            || self.offset().saturating_add(self.len) > 4096
        {
            return false;
        }
        let Some(key) = self.key.strip_prefix(base) else {
            return false;
        };
        let mut parts = key.split('/');
        matches!(
            (parts.next(), parts.next(), parts.next(), parts.next()),
            (Some("segments"), Some(_), Some("manifest"), None)
                | (Some("packs"), Some(_), Some("ledger"), None)
                | (Some("shards"), Some(_), None, None)
        )
    }
    pub fn decode(rev: u64, mut buf: &[u8], size: u64, logical: bool) -> BlobResult<Self> {
        if size == 32 {
            return Err(BlobError::Unavailable);
        }
        let (prev, id) = decode_link(rev, take(&mut buf)?)?;
        let generation = u64::from_be_bytes(take(&mut buf)?);
        let len = u64::from_be_bytes(take(&mut buf)?);
        let n = usize::from(u16::from_be_bytes(take(&mut buf)?));
        let count = usize::from(u16::from_be_bytes(take(&mut buf)?));
        if prev >= rev || n > MAX_KEY_BYTES || count > MAX_KEY_BYTES * 8 {
            return Err(BAD);
        }
        let stamp = if logical {
            let t = u64::from_be_bytes(take(&mut buf)?);
            if take::<8>(&mut buf)? != logical::checksum(rev, id, t) {
                return Err(BAD);
            }
            Some(t)
        } else {
            None
        };
        let key = std::str::from_utf8(buf.split_off(..n).ok_or(BAD)?).map_err(|_| BAD)?;
        check_key(key)?;
        // ALLOC: at most one split per key bit.
        let mut path = Vec::with_capacity(count);
        let mut low = 0;
        for _ in 0..count {
            let i = u16::from_be_bytes(take(&mut buf)?);
            let other = u64::from_be_bytes(take(&mut buf)?);
            if i < low || usize::from(i) >= MAX_KEY_BYTES * 8 || other == 0 || other >= rev {
                return Err(BAD);
            }
            path.push((i, other));
            low = i.saturating_add(1);
        }
        // ALLOC: one bounded logical key.
        let record = Self {
            locations: None,
            stamp,
            prev,
            id,
            generation,
            len,
            // ALLOC: key is bounded by MAX_KEY_BYTES, path by its bit count.
            key: key.to_owned(),
            path,
        };
        if record.offset().checked_add(len) != Some(size) {
            return Err(BAD);
        }
        Ok(record)
    }
}

impl Catalog {
    pub fn record(&self, rev: u64) -> BlobResult<Arc<Record>> {
        self.addressed(rev, None)
    }
    fn addressed(&self, rev: u64, id: Option<&str>) -> BlobResult<Arc<Record>> {
        {
            let cache = self.cache.lock().map_err(|_| BAD)?;
            if let Some(r) = cache.records.get(&rev) {
                return Ok(r.clone());
            }
            if let Some((n, record, _)) = &cache.descriptor
                && *n == rev
            {
                return Ok(record.clone());
            }
        }
        if self.versions.is_some() {
            let r = self.version_record(rev, id)?;
            self.cache.lock().map_err(|_| BAD)?.remember(rev, r.clone());
            return Ok(r);
        }
        // ALLOC: range is capped at MAX_HEADER, even for large segment objects.
        let mut bytes = Vec::new();
        let got = self
            .backing
            .get(
                &self.slot(rev),
                ByteRange::From {
                    start: 0,
                    len: MAX_HEADER as u64,
                },
                &mut [0; 8192],
                &mut |chunk: &[u8]| {
                    bytes.extend_from_slice(chunk);
                    Ok(())
                },
            )
            .map_err(physical_error)?;
        // ALLOC: one metadata record in the bounded path cache.
        let record = Arc::new(Record::decode(rev, &bytes, got.object_len, self.logical)?);
        let mut cache = self.cache.lock().map_err(|_| BAD)?;
        // A remote reader already fetched this prefix to decode the tree.
        // Reuse it only if it contains the entire validated pack.
        if got.bytes == got.object_len
            && bytes.len() as u64 == got.bytes
            && let Some(packs) = &cache.packs
            && let Some(mut capture) = packs.capture(&self.base, &record)
            && let Some(dest) = capture.bytes()
        {
            let offset = usize::try_from(record.offset()).map_err(|_| BAD)?;
            dest.extend_from_slice(bytes.get(offset..).ok_or(BAD)?);
            capture.finish(&record);
        }
        if record
            .key
            .strip_prefix(&self.base)
            .is_some_and(|key| key.starts_with("indices/"))
            && record.cost() <= 1024
            && let Some(budget) = &cache.budget
            && let Ok(charge) = budget.try_reserve(oss_mem::Pool::PageCache, record.cost())
        {
            cache.descriptor = Some((rev, record.clone(), charge));
        }
        cache.remember(rev, record.clone());
        Ok(record)
    }

    // Build the path to a new leaf and return its previous value if present.
    pub fn trace(&self, mut rev: u64, key: &str) -> BlobResult<(Record, Option<Arc<Record>>)> {
        // ALLOC: logical key and at most one entry per bit.
        let root_rev = rev;
        let mut next = Record {
            locations: self.versions.as_ref().map(|_| Box::default()),
            stamp: self.logical.then_some(0),
            prev: 0,
            id: [0; 16],
            generation: 0,
            len: 0,
            // ALLOC: key is bounded by MAX_KEY_BYTES, path by its bit count.
            key: key.to_owned(),
            path: Vec::new(),
        };
        let mut low = 0;
        let mut address = None;
        'descend: while rev != 0 {
            let r = self.addressed(rev, address.as_deref())?;
            if rev == root_rev {
                if let Some(v) = &mut next.locations {
                    v.version = Some(r.version()?.clone());
                    v.changed = r.locations.as_ref().ok_or(BAD)?.changed;
                }
                next.stamp = r.stamp;
            }
            let diff = difference(key, &r.key);
            for (pos, &(split, other)) in r.path.iter().enumerate() {
                if split < low {
                    continue;
                }
                if diff < split {
                    break;
                }
                low = split.saturating_add(1);
                if diff == split {
                    next.path.push((split, rev));
                    if let Some(v) = &mut next.locations {
                        v.refs.push(r.version()?.id.clone());
                        // ALLOC: one version ID of at most 1024 bytes.
                        address = Some(r.reference(pos)?.to_owned());
                    }
                    rev = other;
                    continue 'descend;
                }
                next.path.push((split, other));
                if let Some(v) = &mut next.locations {
                    // ALLOC: one bounded ID per split.
                    v.refs.push(r.reference(pos)?.to_owned());
                }
            }
            if diff == u16::MAX {
                next.prev = rev;
                return Ok((next, Some(r)));
            }
            if diff < low {
                return Err(BAD);
            }
            next.path.push((diff, rev));
            if let Some(v) = &mut next.locations {
                v.refs.push(r.version()?.id.clone());
            }
            break;
        }
        Ok((next, None))
    }

    pub fn page(
        &self,
        root: u64,
        prefix: &str,
        after: &str,
        max: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let mut page = ListPage {
            keys: 0,
            truncated: false,
        };
        // ALLOC: depth-first traversal holds at most one sibling per bit.
        let mut stack = vec![(root, 0, None::<String>)];
        while let Some((rev, low, address)) = stack.pop() {
            if rev == 0 {
                continue;
            }
            let r = self.addressed(rev, address.as_deref())?;
            let pos = r.path.partition_point(|&(i, _)| i < low);
            let node = r.path.get(pos);
            let split = node.map_or(u16::MAX, |n| n.0);
            if (!r.key.starts_with(prefix)
                && difference(&r.key, prefix) < split
                && usize::from(difference(&r.key, prefix)) < prefix.len().saturating_mul(8))
                || (r.key.as_str() < after && difference(&r.key, after) < split)
            {
                continue;
            }
            if let Some(&(i, other)) = node {
                let low = i.saturating_add(1);
                let (left, right) = if bit(&r.key, i) {
                    (other, rev)
                } else {
                    (rev, other)
                };
                let addr = |n| -> BlobResult<Option<String>> {
                    if self.versions.is_none() {
                        Ok(None)
                    } else if n == rev {
                        Ok(Some(r.version()?.id.clone()))
                    } else {
                        // ALLOC: one bounded ID per traversal frame.
                        Ok(Some(r.reference(pos)?.to_owned()))
                    }
                };
                stack.push((right, low, addr(right)?));
                stack.push((left, low, addr(left)?));
            } else if r.generation != DELETED && r.key.starts_with(prefix) && r.key.as_str() > after
            {
                if page.keys == max {
                    page.truncated = true;
                    break;
                }
                visit(&r.key, r.len);
                page.keys = page.keys.saturating_add(1);
            }
        }
        Ok(page)
    }
}

impl LiveStore {
    pub(super) fn tip(&self, c: &Catalog) -> BlobResult<u64> {
        match &self.cut {
            Some(r) => r.get(c.lane).copied().ok_or(BAD),
            None if c.versions.is_some() => c.refresh(),
            None => {
                let tip = c.tip.load(Ordering::Acquire);
                if c.backing
                    .head(&c.slot(tip.checked_add(1).ok_or(BAD)?))?
                    .is_none()
                {
                    Ok(tip)
                } else {
                    // The successor HEAD already proves occupancy. A probe
                    // must begin beyond it, even after a concurrent refresh.
                    c.tip.fetch_max(tip.saturating_add(1), Ordering::AcqRel);
                    c.refresh()
                }
            }
        }
    }
    pub(super) fn lookup(&self, key: &str) -> BlobResult<Option<(String, Arc<Record>)>> {
        let c = self.route(key)?;
        let tip = self.tip(c)?;
        let (next, old) = match c.trace(tip, key) {
            Err(BlobError::Unavailable) if self.cut.is_none() => c.trace(c.refresh()?, key)?,
            other => other?,
        };
        Ok(old
            .filter(|r| r.generation != DELETED)
            .map(|r| (c.slot(next.prev), r)))
    }
}
