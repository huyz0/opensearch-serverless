//! A single conditional PUT installs the tree path and payload. An edge
//! carries its immutable version address, so traversals need no directory.
use super::*;
use crate::versions::{UNSUPPORTED, Version, Versions, valid};
use sha2::{Digest, Sha256};

pub(super) const MARKER: &str = "versioned-v1:4096";
const MAX: usize = 128 * 1024;

pub(super) struct Head {
    pub scan: AtomicBool,
    pub queue: Mutex<Vec<sweep::Candidate>>,
}
impl Head {
    pub fn new(scan: bool) -> Self {
        // ALLOC: lazy bounded queue per journal.
        Self {
            scan: AtomicBool::new(scan),
            queue: Mutex::default(),
        }
    }
}
pub(super) fn storage(store: &dyn BlobStore) -> BlobResult<&dyn Versions> {
    store.versions().ok_or(UNSUPPORTED)
}
pub(super) fn key(base: &str, lane: usize) -> String {
    // ALLOC: bounded source prefix and fixed ordinal.
    format!("{base}live-journal-v3/{lane:04}")
}
#[derive(Default)]
pub(super) struct Locations {
    pub changed: bool,
    pub version: Option<Version>,
    pub refs: Vec<String>,
    pub extra: usize,
}
impl Locations {
    pub fn cost(&self) -> usize {
        let base = size_of::<Self>()
            .saturating_add(self.refs.capacity().saturating_mul(size_of::<String>()));
        let tags = self
            .version
            .as_ref()
            .map_or(0, |v| v.tag.capacity().saturating_add(v.id.capacity()));
        self.refs.iter().fold(base.saturating_add(tags), |n, s| {
            n.saturating_add(s.capacity())
        })
    }
}
impl Record {
    pub(super) fn version(&self) -> BlobResult<&Version> {
        self.locations
            .as_ref()
            .and_then(|l| l.version.as_ref())
            .ok_or(BAD)
    }
    pub(super) fn reference(&self, i: usize) -> BlobResult<&str> {
        self.locations
            .as_ref()
            .and_then(|l| l.refs.get(i))
            .map(String::as_str)
            .ok_or(BAD)
    }
    pub(super) fn envelope(&mut self, rev: u64) -> BlobResult<Vec<u8>> {
        let header = self.encode(rev)?;
        let Some(l) = &mut self.locations else {
            return Ok(header);
        };
        if l.refs.len() != self.path.len() {
            return Err(BAD);
        }
        let n = l.refs.iter().try_fold(37usize, |n, s| {
            n.checked_add(s.len().saturating_add(2)).ok_or(BAD)
        })?;
        let size = n
            .checked_add(header.len())
            .filter(|n| *n <= MAX)
            .ok_or(INVALID)?;
        // ALLOC: bounded path and identifiers only, value streams separately.
        let mut buf = Vec::with_capacity(size);
        l.changed |= self.prev != 0;
        buf.extend(rev.to_be_bytes());
        buf.push(u8::from(l.changed));
        let check = Sha256::digest(&buf);
        buf.extend(&check[..8]);
        buf.extend(u32::try_from(n).map_err(|_| BAD)?.to_be_bytes());
        for id in &l.refs {
            buf.extend(u16::try_from(id.len()).map_err(|_| BAD)?.to_be_bytes());
            buf.extend(id.as_bytes());
        }
        let digest = Sha256::new()
            .chain_update(&buf)
            .chain_update(&header)
            .finalize();
        buf.extend(&digest[..16]);
        buf.extend(header);
        l.extra = n;
        Ok(buf)
    }
}
fn summary(bytes: &[u8]) -> BlobResult<(u64, bool)> {
    let first = bytes.get(..17).ok_or(BAD)?;
    let n = u64::from_be_bytes(*first.first_chunk().ok_or(BAD)?);
    if n == 0 || first[8] > 1 || Sha256::digest(&first[..9])[..8] != first[9..] {
        return Err(BAD);
    }
    Ok((n, first[8] != 0))
}
fn decode(bytes: &[u8], len: u64, v: Version) -> BlobResult<(u64, Arc<Record>)> {
    let (rev, changed) = summary(bytes)?;
    let n = u32::from_be_bytes(bytes.get(17..21).ok_or(BAD)?.try_into().map_err(|_| BAD)?) as usize;
    let end = n.checked_sub(16).ok_or(BAD)?;
    let mut ids = bytes.get(21..end).ok_or(BAD)?;
    let mut r = Record::decode(
        rev,
        bytes.get(n..).ok_or(BAD)?,
        len.checked_sub(n as u64).ok_or(BAD)?,
        true,
    )?;
    let size = usize::try_from(r.offset()).map_err(|_| BAD)?;
    let header = bytes[n..].get(..size).ok_or(BAD)?;
    let digest = Sha256::new()
        .chain_update(&bytes[..end])
        .chain_update(header)
        .finalize();
    if digest[..16] != bytes[end..n] {
        return Err(BAD);
    }
    // ALLOC: one identifier per split, bounded by MAX.
    let mut refs = Vec::with_capacity(r.path.len());
    for _ in &r.path {
        let size = usize::from(u16::from_be_bytes(
            *ids.split_off(..2)
                .and_then(|s| s.first_chunk())
                .ok_or(BAD)?,
        ));
        let id = std::str::from_utf8(ids.split_off(..size).ok_or(BAD)?).map_err(|_| BAD)?;
        if !valid(id) {
            return Err(BAD);
        }
        // ALLOC: one validated ID, at most 1024 bytes.
        refs.push(id.to_owned());
    }
    if !ids.is_empty() {
        return Err(BAD);
    }
    // ALLOC: one record and its bounded address vector.
    r.locations = Some(Box::new(Locations {
        changed,
        version: Some(v),
        refs,
        extra: n,
    }));
    Ok((rev, Arc::new(r)))
}
fn fetch(store: &dyn Versions, key: &str, id: Option<&str>) -> BlobResult<(u64, Arc<Record>)> {
    // ALLOC: range capped at MAX, independent of segment length.
    let mut bytes = Vec::new();
    let (got, v) = store.read(
        key,
        id,
        ByteRange::From {
            start: 0,
            len: MAX as u64,
        },
        &mut [0; 8192],
        &mut |b: &[u8]| {
            if bytes.len().saturating_add(b.len()) > MAX {
                return Err(BAD);
            }
            bytes.extend_from_slice(b);
            Ok(())
        },
    )?;
    decode(&bytes, got.object_len, v)
}
pub(super) fn discover(
    store: &dyn BlobStore,
    base: &str,
    changed: &mut [bool; WIDE],
) -> BlobResult<Vec<u64>> {
    let io = storage(store)?;
    // ALLOC: one fixed ordinal per physical journal and one derived prefix.
    let mut present = [false; WIDE];
    let prefix = format!("{base}live-journal-v3/");
    let mut after = None;
    loop {
        let mut bad = false;
        let mut last = None;
        // LIST: find populated journals without probing every empty partition.
        let page = store.list_prefix(&prefix, after.as_deref(), 1000, &mut |k, _| {
            if let Some(i) = k
                .strip_prefix(&prefix)
                .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|i| *i < WIDE && !present[*i])
            {
                present[i] = true;
                last = Some(i)
            } else {
                bad = true
            }
        })?;
        if bad {
            return Err(BAD);
        }
        if !page.truncated {
            break;
        }
        after = Some(key(base, last.ok_or(BAD)?));
    }
    // ALLOC: one position per lane.
    let mut tips = vec![0; WIDE];
    for (i, exists) in present.into_iter().enumerate() {
        if exists {
            let mut data = [0; 17];
            let mut dst = &mut data[..];
            let (out, _) = io.read(
                &key(base, i),
                None,
                ByteRange::From { start: 0, len: 17 },
                &mut [0; 17],
                &mut |b: &[u8]| {
                    dst.split_off_mut(..b.len()).ok_or(BAD)?.copy_from_slice(b);
                    Ok(())
                },
            )?;
            if out.bytes != 17 {
                return Err(BAD);
            }
            (tips[i], changed[i]) = summary(&data)?;
        }
    }
    Ok(tips)
}
impl LiveStore {
    pub(super) fn discover_tips(&self) -> BlobResult<Vec<u64>> {
        if self.catalog.versions.is_some() {
            discover(&*self.catalog.backing, self.base(), &mut [false; WIDE])
        } else {
            wide::discover(&*self.catalog.backing, self.base())
        }
    }
}
impl Catalog {
    pub(super) fn fetch_version(&self, id: Option<&str>) -> BlobResult<(u64, Arc<Record>)> {
        fetch(storage(&*self.backing)?, &self.journal, id)
    }
    pub(super) fn current_version(&self) -> BlobResult<u64> {
        match self.fetch_version(None) {
            Ok((rev, r)) => {
                self.cache.lock().map_err(|_| BAD)?.remember(rev, r);
                Ok(rev)
            }
            Err(BlobError::NotFound) if self.tip.load(Ordering::Acquire) == 0 => Ok(0),
            Err(e) => Err(physical_error(e)),
        }
    }
    pub(super) fn version_record(&self, rev: u64, id: Option<&str>) -> BlobResult<Arc<Record>> {
        let (n, r) = self.fetch_version(id).map_err(physical_error)?;
        if n == rev {
            return Ok(r);
        }
        if id.is_some() || n < rev {
            return Err(BAD);
        }
        let mut marker = r.version()?.id.clone();
        // A cold cut has only an ordinal. Bound the walk by the initial head,
        // even if newer writes continue throughout the search.
        let io = storage(&*self.backing)?;
        let mut high = n;
        while high > rev {
            // LIST: resolve a cold pin or ambiguous write. Tree edges already carry IDs.
            let page = io.history(&self.journal, Some(&marker))?;
            let Some(last) = page.last() else { break };
            let (low, record) = self.fetch_version(Some(last)).map_err(physical_error)?;
            if low >= high {
                return Err(BAD);
            }
            if low == rev {
                return Ok(record);
            }
            if low < rev {
                let mut a = 0usize;
                let mut b = page.len().saturating_sub(1);
                while a < b {
                    let mid = a.midpoint(b);
                    let (m, r) = self
                        .fetch_version(Some(&page[mid]))
                        .map_err(physical_error)?;
                    match m.cmp(&rev) {
                        std::cmp::Ordering::Equal => return Ok(r),
                        std::cmp::Ordering::Greater => a = mid.saturating_add(1),
                        std::cmp::Ordering::Less => b = mid,
                    }
                }
                break;
            }
            marker = last.clone();
            high = low;
        }
        Err(BlobError::Unavailable)
    }
    pub(super) fn append_version(
        &self,
        rev: u64,
        r: &mut Record,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<bool> {
        let io = storage(&*self.backing)?;
        let l = r.locations.as_mut().ok_or(BAD)?;
        let tag = l.version.as_ref().map(|v| v.tag.as_str());
        if (rev == 1) != tag.is_none() {
            return Err(BAD);
        }
        let version = match io.append(&self.journal, tag, body, buf) {
            Ok(Some(v)) => v,
            Ok(None) => return Ok(false),
            Err(e @ (BlobError::Unavailable | BlobError::Conflict)) => {
                // Never replay an ambiguous success if a later GC has removed its proof.
                let record = self.version_record(rev, None).map_err(|_| e.clone())?;
                if record.id != r.id {
                    return Err(e);
                }
                record.version()?.clone()
            }
            Err(e) => return Err(e),
        };
        l.version = Some(version);
        Ok(true)
    }
}
