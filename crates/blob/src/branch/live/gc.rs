//! Never reopen a publication slot. Keep the predecessor number for
//! subsequent passes after a cut is released.
use super::*;
use crate::SliceSource;

const BATCH: usize = 2048;

// During an ascending pass the next update often points to the link
// just read. Discard all observations before switching lanes or retrying.
type Links = [(u64, (u64, [u8; 16], bool)); 64];
fn link_index(rev: u64) -> usize {
    usize::from(rev.to_le_bytes()[0] & 63)
}

impl Catalog {
    fn identity(&self, rev: u64) -> BlobResult<(u64, [u8; 16], bool)> {
        self.inspect_slot(rev, false)
    }
    fn inspect_slot(&self, rev: u64, retain: bool) -> BlobResult<(u64, [u8; 16], bool)> {
        // A cold collector reads the eligibility header in the same request
        // as the link. Publication confirmation still reads just 32 bytes.
        let mut bytes = [0; 4096];
        let limit = if retain { 4096usize } else { 32 };
        let mut dest = &mut bytes[..limit];
        let got = self.backing.get(
            &self.slot(rev),
            ByteRange::From {
                start: 0,
                len: limit as u64,
            },
            &mut [0; 32],
            &mut |chunk: &[u8]| {
                dest.split_off_mut(..chunk.len())
                    .ok_or(BAD)?
                    .copy_from_slice(chunk);
                Ok(())
            },
        )?;
        if got.bytes < 32
            || got.bytes != got.object_len.min(limit as u64)
            || limit.saturating_sub(dest.len()) as u64 != got.bytes
        {
            return Err(BAD);
        }
        let (prev, id) = tree::decode_link(rev, bytes[..32].try_into().map_err(|_| BAD)?)?;
        let done = got.object_len == 32
            || (retain
                && got.object_len <= 4096
                && Record::decode(
                    rev,
                    &bytes[..usize::try_from(got.object_len).map_err(|_| BAD)?],
                    got.object_len,
                    self.logical,
                )?
                .retain(&self.base));
        Ok((prev, id, done))
    }

    pub fn committed(&self, rev: u64, id: [u8; 16]) -> BlobResult<bool> {
        Ok(self.identity(rev)?.1 == id)
    }

    fn predecessor(&self, rev: u64, recent: &mut Links) -> BlobResult<u64> {
        if let Some(prev) = self.cache.lock().map_err(|_| BAD)?.previous(rev) {
            return Ok(prev);
        }
        let link = self.identity(rev)?;
        recent[link_index(rev)] = (rev, link);
        Ok(link.0)
    }
}

impl LiveStore {
    // Known occupied slots are a safe lower bound. Reuse them while a
    // local backlog is available, then refresh before reporting idle.
    fn collection_tips(&self, cursor: &[u64], local: Option<bool>) -> BlobResult<Vec<u64>> {
        // ALLOC: one high-water mark per durable journal.
        let mut known = Vec::with_capacity(WIDE);
        let mut pending = 0u64;
        for (lane, &start) in self.lanes.iter().zip(cursor) {
            let tip = lane.tip.load(Ordering::Acquire);
            pending = pending.saturating_add(tip.saturating_sub(start));
            known.push(tip);
        }
        if local.unwrap_or(pending >= 128) {
            return Ok(known);
        }
        let tips = wide::discover(&*self.catalog.backing, self.base())?;
        for (lane, &tip) in self.lanes.iter().zip(&tips) {
            lane.tip.fetch_max(tip, Ordering::AcqRel);
        }
        Ok(tips)
    }

    /// Sweep all changed versioned journals, or compact one 128-entry slot page.
    /// The first CAS invalidates forks that sampled an older tip. A fork
    /// starting later can only pin at or beyond the end of this page.
    ///
    /// # Errors
    /// Conflicting control changes or failed IO. Retry from the saved cursor.
    pub fn collect(&self) -> BlobResult<(usize, usize)> {
        self.collect_page(None, None)
    }

    /// Drain up to 2,048 locally observed publications with a shared
    /// fence and cursor update. A full batch requests another tick.
    /// Refresh on each 128th active pass for abandoned remote work. Startup
    /// and explicit collection retain their independent discovery paths.
    ///
    /// # Errors
    /// The same conflicts and storage failures as [Self::collect].
    pub fn collect_observed(&self) -> BlobResult<(usize, usize)> {
        let turn = self.gc_turn.fetch_add(1, Ordering::Relaxed);
        let result = self.collect_page(Some(turn % 128 != 127), None)?;
        if result.0 == BATCH {
            self.request_collection();
        }
        Ok(result)
    }

    /// Disable small-record retention and reclaim through a fixed, freshly
    /// discovered horizon. The first control CAS durably rewinds GC once.
    /// Subsequent invocations resume without resetting any committed progress.
    /// Existing branch pins and permanent 32-byte receipts remain in force.
    ///
    /// # Errors
    /// Non-logical or child view, concurrent checkpoint, control conflict or IO failure.
    pub fn reclaim_metadata(&self) -> BlobResult<(usize, usize)> {
        if self.catalog.versions.is_some() || !self.catalog.logical || self.cut.is_some() {
            return Err(INVALID);
        }
        let mut state = self.catalog.control()?;
        if state
            .pending
            .as_ref()
            .is_some_and(|r| r.active().unwrap_or(true))
        {
            return Err(BlobError::Conflict);
        }
        let bound = wide::discover(&*self.catalog.backing, self.base())?;
        for (i, &tip) in bound.iter().enumerate() {
            if tip < state.cursor[i]
                || state
                    .pins
                    .values()
                    .any(|(cut, _)| cut.as_ref().is_some_and(|r| r[i] > tip))
            {
                return Err(BAD);
            }
        }
        if state.retain_small {
            state.retain_small = false;
            state.cursor.fill(0);
            state.save(&self.catalog)?;
            self.request_collection();
        }
        let mut totals = (0usize, 0usize);
        loop {
            let (n, m) = self.collect_page(None, Some(&bound))?;
            totals.0 = totals.0.saturating_add(n);
            totals.1 = totals.1.saturating_add(m);
            if n < BATCH {
                return Ok(totals);
            }
        }
    }

    fn collect_page(
        &self,
        local: Option<bool>,
        bound: Option<&[u64]>,
    ) -> BlobResult<(usize, usize)> {
        self.expire_due()?;
        let mut state = self.catalog.control()?;
        self.observe_drains(&state)?;
        self.expiry_due.store(state.wake(), Ordering::Release);
        self.recovery_due
            .store(state.recovery_time(), Ordering::Release);
        if let Some(name) = state.purge_candidate() {
            // ALLOC: one validated branch name for the current page.
            let name = name.to_owned();
            if !self.purge_page(&state.local(&name))? {
                state.lifetimes.get_mut(&name).ok_or(BAD)?.purged = true;
                state.save(&self.catalog)?;
            }
            if state.purge_candidate().is_some() {
                self.request_collection();
            }
        }
        if self.catalog.versions.is_some() {
            return self.sweep_versions(local.is_none(), &state);
        }
        // ALLOC: at most one tip and quota per journal.
        let mut tips = if let Some(limit) = bound {
            // ALLOC: one 4,096-entry vector, independent of publication count.
            limit.to_vec()
        } else if self.catalog.wide {
            self.collection_tips(&state.cursor, local)?
        } else {
            self.lanes
                .iter()
                .map(|c| c.latest())
                .collect::<BlobResult<Vec<_>>>()?
        };
        if state
            .pending
            .as_ref()
            .is_some_and(|r| matches!(r.active(), Ok(false)))
        {
            state.pending = None;
        }
        if bound.is_some() && state.pending.is_some() {
            // A short page must not report completed administrative cleanup
            // when a live reservation is still holding back collection.
            return Err(BlobError::Conflict);
        }
        if let Some(r) = &state.pending {
            for (tip, floor) in tips.iter_mut().zip(&r.floor) {
                if *tip > *floor {
                    self.deferred_gc.store(r.expires, Ordering::Release);
                    *tip = *floor;
                }
            }
        }
        // ALLOC: a cursor per journal. Share a page fairly even with a hot first writer.
        let mut ends = state.cursor.clone();
        if state.generation != self.gc_generation.load(Ordering::Acquire) {
            for c in self.lanes.iter() {
                c.verify_through
                    .fetch_max(c.tip.load(Ordering::Acquire), Ordering::AcqRel);
            }
        }
        let limit = if local.is_some() || bound.is_some() {
            BATCH
        } else {
            128
        };
        // ALLOC: at most one queue entry per physical journal. Rotate only
        // nonempty lanes, so one hot lane costs one scan plus the batch.
        let mut active = std::collections::VecDeque::with_capacity(ends.len());
        let first = state.next_lane;
        for i in (first..ends.len()).chain(0..first) {
            if ends[i] < tips[i] {
                active.push_back(i);
            }
        }
        let mut examined = 0usize;
        while examined < limit {
            let Some(i) = active.pop_front() else { break };
            ends[i] = ends[i].saturating_add(1);
            examined = examined.saturating_add(1);
            if self.catalog.wide {
                state.next_lane = i.saturating_add(1) % WIDE;
            }
            if ends[i] < tips[i] {
                active.push_back(i);
            }
        }
        if examined == 0 {
            return Ok((0, 0));
        }
        let mut compacted = 0usize;
        for (c, &end) in self.lanes.iter().zip(&ends) {
            let start = state.cursor[c.lane];
            if start >= end {
                continue;
            }
            // ALLOC: one ordered pair per active branch in the bounded registry.
            let pins: std::collections::BTreeSet<_> = state
                .pins
                .values()
                .filter_map(|(cut, index)| cut.as_ref().map(|r| (r[c.lane], index.clone())))
                // ALLOC: active pins fit in the bounded control register.
                .collect();
            let mut recent = [(0, (0, [0; 16], false)); 64];
            for until in start.saturating_add(1)..=end {
                let rev = c.predecessor(until, &mut recent)?;
                if rev == 0
                    || (state.retain_small
                        && c.cache.lock().map_err(|_| BAD)?.retained(self.base(), rev))
                {
                    continue;
                }
                // ALLOC: two empty strings mark inclusive and exclusive bounds.
                let mut scopes = pins.range((rev, String::new())..(until, String::new()));
                if scopes.clone().any(|(_, index)| index.is_empty()) {
                    continue;
                }
                // Only this lane's current pass can reuse an observed link.
                // The retained layout also needs to inspect the full header.
                let (seen, link) = recent[link_index(rev)];
                let cached = if seen == rev && !state.retain_small {
                    Some(link)
                } else if local.is_some()
                    && until > c.verify_through.load(Ordering::Acquire)
                    && scopes.clone().next().is_none()
                {
                    c.cache.lock().map_err(|_| BAD)?.take_link(rev)
                } else {
                    None
                };
                let (prev, id, done) = match cached {
                    Some(link) => link,
                    None => c.inspect_slot(rev, state.retain_small)?,
                };
                if done {
                    continue;
                }
                let header = if scopes.clone().next().is_some() {
                    // A scoped cut can still traverse another index's path.
                    let r = c.record(rev)?;
                    let key = r.key.strip_prefix(self.base()).ok_or(BAD)?;
                    if r.len == 0 || scopes.any(|(_, i)| BranchStore::in_scope(Some(i), key)) {
                        continue;
                    }
                    Some(r.without_value(rev)?)
                } else {
                    None
                };
                // The first destructive operation invalidates earlier
                // samplers. Later forks must cover this entire horizon.
                if compacted == 0 {
                    state.save(&self.catalog)?;
                }
                let link = tree::link(rev, prev, id);
                let value = header.as_deref().unwrap_or(&link);
                c.backing
                    .put(&c.slot(rev), &mut SliceSource::new(value), &mut [0; 8192])?;
                compacted = compacted.saturating_add(1);
            }
        }
        state.cursor = ends;
        state.save(&self.catalog)?;
        self.gc_generation
            .store(state.generation, Ordering::Release);
        Ok((examined, compacted))
    }

    /// Remove a stopped and retired child's private objects.
    ///
    /// # Errors
    /// Missing or active child, or failed storage operation.
    pub fn purge(&self, name: &str) -> BlobResult<()> {
        root(name)?;
        let control = self.catalog.control()?;
        if !matches!(control.pins.get(name), Some((None, _))) {
            return Err(BlobError::Conflict);
        }
        while self.purge_page(&control.local(name))? {}
        Ok(())
    }

    fn purge_page(&self, prefix: &str) -> BlobResult<bool> {
        let store = &self.catalog.backing;
        // ALLOC: at most 128 child keys and references.
        let mut keys = Vec::with_capacity(128);
        // LIST: bounded inventory of a retired child's private prefix.
        let page = store.list_prefix(prefix, None, 128, &mut |k, _| {
            // ALLOC: bounded physical object key.
            keys.push(k.to_owned());
        })?;
        if !keys.is_empty() {
            // ALLOC: at most 128 references.
            store.delete_many(&keys.iter().map(String::as_str).collect::<Vec<_>>())?;
        }
        Ok(page.truncated)
    }
}
