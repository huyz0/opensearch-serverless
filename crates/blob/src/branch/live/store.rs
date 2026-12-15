//! A single conditional creation commits both the new path and the value.
use super::*;
use crate::{
    SliceSource,
    register::{Decoder, RegisterSource, check_value, next_generation},
    store::check_list,
};
use tree::DELETED;

struct Publication<'a> {
    capture: Option<&'a mut Vec<u8>>,
    header: SliceSource<'a>,
    value: &'a mut dyn ChunkSource,
}
impl ChunkSource for Publication<'_> {
    fn len(&self) -> u64 {
        self.header.len().saturating_add(self.value.len())
    }
    fn rewind(&mut self) -> BlobResult<()> {
        if let Some(bytes) = &mut self.capture {
            bytes.clear();
        }
        self.header.rewind()?;
        self.value.rewind()
    }
    fn fill(&mut self, buf: &mut [u8]) -> BlobResult<usize> {
        let n = self.header.fill(buf)?;
        if n != 0 {
            return Ok(n);
        }
        let n = self.value.fill(buf)?;
        if let Some(bytes) = &mut self.capture {
            if bytes.len().saturating_add(n) <= bytes.capacity() {
                bytes.extend_from_slice(buf.get(..n).ok_or(BAD)?);
            } else {
                self.capture = None;
            }
        }
        Ok(n)
    }
}

const SMALL: usize = 4096;

struct Entry {
    record: std::sync::Weak<Record>,
    bytes: [u8; SMALL],
}

pub(super) struct Values {
    packs: Option<Arc<packs::Packs>>,
    _charge: oss_mem::Reservation,
    entries: Vec<Mutex<Entry>>,
}

impl LiveStore {
    /// Enable bounded source metadata and pack reuse across clones. The live tip
    /// is still checked before every lookup. Skip caching under pressure.
    pub fn cache_metadata(&self, budget: &oss_mem::MemoryBudget) {
        use oss_mem::Pool;
        let size = size_of::<Mutex<Entry>>();
        let count = (budget.limit(Pool::PageCache) / 64)
            .checked_div(size)
            .unwrap_or_default()
            .min(256);
        if count == 0 || self.values.get().is_some() {
            return;
        }
        if let Ok(charge) = budget.try_reserve(Pool::PageCache, count.saturating_mul(size)) {
            let entries = (0..count)
                .map(|_| {
                    Mutex::new(Entry {
                        record: std::sync::Weak::new(),
                        bytes: [0; SMALL],
                    })
                })
                // ALLOC: reserved up front, at most 256 fixed metadata buffers.
                .collect();
            // ALLOC: one charged pack cache shared by all journals.
            let packs = packs::Packs::new(budget).map(Arc::new);
            for c in self.lanes.iter() {
                if let Ok(mut cache) = c.cache.lock() {
                    cache.budget = Some(budget.clone());
                    cache.packs = packs.clone();
                }
            }
            let _ = self.values.set(Values {
                packs,
                _charge: charge,
                entries,
            });
        }
    }

    fn value_entry(&self, r: &Record) -> Option<&Mutex<Entry>> {
        let entries = &self.values.get()?.entries;
        let key = r.key.strip_prefix(self.base())?;
        if self.cut.is_some()
            || !(key.starts_with("indices/")
                || key.starts_with("segments/") && key.ends_with("/manifest"))
        {
            return None;
        }
        entries.get(usize::from(r.id[0]).checked_rem(entries.len())?)
    }

    fn publish(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
        expected: Option<u64>,
        generation: u64,
    ) -> BlobResult<SwapOutcome> {
        if self.cut.is_some() {
            return Err(BlobError::Denied);
        }
        let c = self.route(key)?;
        let _writer = c.writer.lock().map_err(|_| BAD)?;
        let mut tip = c.tip.load(Ordering::Acquire);
        for _ in 0..16 {
            let (mut next, old) = match c.trace(tip, key) {
                Err(BlobError::Unavailable) if c.refresh()? != tip => {
                    tip = c.tip.load(Ordering::Acquire);
                    continue;
                }
                result => result?,
            };
            let visible = old.as_ref().filter(|r| r.generation != DELETED);
            let seen = visible
                .as_ref()
                .map_or(Some(0), |r| (r.generation != 0).then_some(r.generation));
            if (expected.is_some() && expected != seen)
                || (generation == DELETED && visible.is_none())
            {
                let refreshed = c.refresh()?;
                if refreshed != tip {
                    tip = refreshed;
                    continue;
                }
                return Ok(SwapOutcome::Conflict(seen));
            }
            let rev = tip.checked_add(1).ok_or(BAD)?;
            next.generation = generation;
            next.len = body.len();
            getrandom::fill(&mut next.id).map_err(|_| BlobError::Unavailable)?;
            if let Some(t) = &mut next.stamp {
                *t = (*t).max(logical::now()?);
            }
            let header = next.envelope(rev)?;
            let mut capture = self
                .values
                .get()
                .and_then(|v| v.packs.as_ref())
                .and_then(|p| p.capture(self.base(), &next));
            let mut payload = Publication {
                capture: capture.as_mut().and_then(packs::Capture::bytes),
                header: SliceSource::new(&header),
                value: body,
            };
            // Tag the physical attempt, after any wait behind another writer.
            let epoch = if c.wide { self.observer.epoch() } else { 0 };
            let attempt = c.logical.then(|| self.watch.attempt());
            let created = if c.versions.is_some() {
                c.append_version(rev, &mut next, &mut payload, buf)?
            } else {
                match c.backing.create_if_absent(&c.slot(rev), &mut payload, buf) {
                    Ok(CreateOutcome::Created) => true,
                    Ok(CreateOutcome::AlreadyExists) => c.committed(rev, next.id)?,
                    Err(e @ (BlobError::Unavailable | BlobError::Conflict)) => {
                        if !c.committed(rev, next.id).unwrap_or(false) {
                            return Err(e);
                        }
                        true
                    }
                    Err(e) => return Err(e),
                }
            };
            if created {
                if let Some(head) = &c.versions
                    && let Some(old) = old
                {
                    head.enqueue(next.prev, rev, old.version()?.id.clone())?;
                }
                let mut cache = c.cache.lock().map_err(|_| BAD)?;
                c.tip.fetch_max(rev, Ordering::AcqRel);
                if c.wide {
                    c.evidence.record(epoch, rev);
                }
                // ALLOC: one metadata record in the bounded cache.
                let record = Arc::new(next);
                cache.remember(rev, record.clone());
                drop(cache);
                if let Some(capture) = capture {
                    capture.finish(&record);
                }
                // Only register publications carry a nonzero live generation.
                // Reuse the bounded local encoder after a successful PUT.
                if generation != 0
                    && generation != DELETED
                    && record.len <= SMALL as u64
                    && let Some(entry) = self.value_entry(&record)
                    && let Ok(mut entry) = entry.try_lock()
                    && body.rewind().is_ok()
                {
                    entry.record = std::sync::Weak::new();
                    if body
                        .fill(&mut entry.bytes)
                        .is_ok_and(|n| n as u64 == record.len)
                    {
                        entry.record = Arc::downgrade(&record);
                    }
                }
                if let Some(a) = attempt {
                    self.watch.committed(a, c.lane, rev);
                }
                c.dirty.store(true, Ordering::Relaxed);
                return Ok(SwapOutcome::Applied(generation));
            }
            body.rewind()?;
            tip = c.refresh()?;
        }
        Err(BlobError::Conflict)
    }
}
impl BlobStore for LiveStore {
    fn meter(&self) -> &Meter {
        self.catalog.backing.meter()
    }
    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        if !self.indexed(key)? {
            return self.catalog.backing.get(key, range, buf, sink);
        }
        for attempt in 0..2 {
            let (slot, r) = self.lookup(key)?.ok_or(BlobError::NotFound)?;
            let (start, len) = match range {
                ByteRange::Full if r.len == 0 => {
                    return Ok(GetOutcome {
                        object_len: 0,
                        bytes: 0,
                    });
                }
                ByteRange::Full => (0, r.len),
                ByteRange::From { start, len } => (start, len),
            };
            if self.cut.is_none()
                && !buf.is_empty()
                && len != 0
                && let Some(packs) = self.values.get().and_then(|v| v.packs.as_ref())
                && let Some(block) = packs.find(self.base(), &r)
            {
                return block.stream(start, len, buf.len(), sink);
            }
            let physical = ByteRange::From {
                start: r.offset().checked_add(start).ok_or(INVALID)?,
                len,
            };
            let entry = if start == 0 && len == r.len && len <= SMALL as u64 && !buf.is_empty() {
                self.value_entry(&r)
            } else {
                None
            };
            let mut copy = [0; SMALL];
            if let Some(entry) = entry {
                let hit = {
                    let cached = entry.lock().map_err(|_| BAD)?;
                    // Weak keeps the allocation identity unique across eviction.
                    if cached.record.as_ptr() == Arc::as_ptr(&r) {
                        copy = cached.bytes;
                        true
                    } else {
                        false
                    }
                };
                if hit {
                    for chunk in copy[..usize::try_from(len).map_err(|_| BAD)?].chunks(buf.len()) {
                        sink.accept(chunk)?;
                    }
                    return Ok(GetOutcome {
                        object_len: len,
                        bytes: len,
                    });
                }
            }
            let mut filled = 0usize;
            let mut delivered = false;
            let mut receive = |chunk: &[u8]| {
                delivered = true;
                if entry.is_some() {
                    let end = filled.saturating_add(chunk.len());
                    copy.get_mut(filled..end).ok_or(BAD)?.copy_from_slice(chunk);
                    filled = end;
                }
                sink.accept(chunk)
            };
            let backing = &*self.catalog.backing;
            let outcome = if r.locations.is_some() {
                versioned::storage(backing)?
                    .read(&slot, Some(&r.version()?.id), physical, buf, &mut receive)
                    .map(|(out, _)| out)
            } else {
                backing.get(&slot, physical, buf, &mut receive)
            };
            let got = match outcome {
                Err(BlobError::NotFound)
                    if r.locations.is_some()
                        && !delivered
                        && attempt == 0
                        && self.cut.is_none() =>
                {
                    continue;
                }
                Err(BlobError::InvalidRange)
                    if !delivered && attempt == 0 && self.cut.is_none() && start < r.len =>
                {
                    continue;
                }
                result => result.map_err(physical_error)?,
            };
            if got.object_len != r.offset().saturating_add(r.len) {
                return Err(BAD);
            }
            if let Some(entry) = entry
                && filled as u64 == len
                && got.bytes == len
            {
                *entry.lock().map_err(|_| BAD)? = Entry {
                    record: Arc::downgrade(&r),
                    bytes: copy,
                };
            }
            return Ok(GetOutcome {
                object_len: r.len,
                bytes: got.bytes,
            });
        }
        Err(BlobError::Unavailable)
    }
    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.check_unconditional(key)?;
        if !self.indexed(key)? {
            return self.catalog.backing.put(key, body, buf);
        }
        self.publish(key, body, buf, None, 0).map(|_| ())
    }
    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.check_unconditional(key)?;
        if !self.indexed(key)? {
            return self.catalog.backing.create_if_absent(key, body, buf);
        }
        Ok(match self.publish(key, body, buf, Some(0), 0)? {
            SwapOutcome::Applied(_) => CreateOutcome::Created,
            _ => CreateOutcome::AlreadyExists,
        })
    }
    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        if !self.indexed(key)? {
            return self.catalog.backing.head(key);
        }
        Ok(self.lookup(key)?.map(|(_, r)| ObjectMeta { len: r.len }))
    }
    fn age_millis(&self, key: &str) -> BlobResult<Option<u64>> {
        if !self.indexed(key)? {
            return self.catalog.backing.age_millis(key);
        }
        let Some((slot, r)) = self.lookup(key)? else {
            return Ok(None);
        };
        if r.locations.is_some() {
            return versioned::storage(&*self.catalog.backing)?.age(&slot, &r.version()?.id);
        }
        self.catalog.backing.age_millis(&slot)
    }
    fn delete(&self, key: &str) -> BlobResult<()> {
        self.check_cleanup(key)?;
        if !self.indexed(key)? {
            return self.catalog.backing.delete(key);
        }
        self.publish(
            key,
            &mut SliceSource::new(&[]),
            &mut [0; 8192],
            None,
            DELETED,
        )
        .map(|_| ())
    }
    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        for key in keys {
            self.check_cleanup(key)?;
            self.indexed(key)?;
        }
        if keys.iter().all(|k| self.indexed(k) == Ok(false)) {
            return self.catalog.backing.delete_many(keys);
        }
        for key in keys {
            self.delete(key)?
        }
        Ok(())
    }
    // LIST: logical pages walk the selected revision in lexical order.
    fn list_prefix(
        &self,
        prefix: &str,
        after: Option<&str>,
        max: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        let max = check_list(prefix, after, max)?;
        if !self.indexed(prefix)? {
            // LIST: runtime and child namespaces keep their native listing.
            return self.catalog.backing.list_prefix(prefix, after, max, visit);
        }
        self.merged_page(prefix, after.unwrap_or(""), max, visit)
    }
    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        if !self.indexed(key)? {
            return self.catalog.backing.read_register(key, buf);
        }
        let mut decoder = Decoder::new(buf);
        match self.get(
            key,
            ByteRange::Full,
            &mut [0; 8192],
            &mut |chunk: &[u8]| decoder.feed(chunk),
        ) {
            Ok(_) => decoder.finish(),
            Err(BlobError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        let apply = || {
            if !self.indexed(key)? {
                return self.catalog.backing.swap_register(key, expected, value);
            }
            check_value(value)?;
            let generation = next_generation(expected)?;
            self.publish(
                key,
                &mut RegisterSource::new(generation, value),
                &mut [0; 8192],
                Some(expected),
                generation,
            )
        };
        if self.process.is_some() && self.policy_key(key) {
            return self.access().policy_swap(key, self, expected, value, apply);
        }
        apply()
    }
    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        if !(self.process.is_some() && self.policy_key(key)) && !self.indexed(key)? {
            return self.catalog.backing.create_register(key, value);
        }
        self.swap_register(key, 0, value)
    }
    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.check_unconditional(key)?;
        if !self.indexed(key)? {
            return self.catalog.backing.delete_register(key, expected);
        }
        Ok(matches!(
            self.publish(
                key,
                &mut SliceSource::new(&[]),
                &mut [0; 8192],
                Some(expected),
                DELETED
            )?,
            SwapOutcome::Applied(_)
        ))
    }
    fn validate_key(&self, key: &str) -> BlobResult<()> {
        self.indexed(key).map(|_| ())
    }
}
