//! Version GC has no durable cursor. Local hints are disposable. Cold
//! recovery rediscovers exact versions and proves supersession per key.
use super::*;
use std::collections::BTreeMap;

pub(super) struct Candidate {
    rev: u64,
    until: u64,
    id: String,
}
impl versioned::Head {
    pub fn enqueue(&self, rev: u64, until: u64, id: String) -> BlobResult<()> {
        let mut q = self.queue.lock().map_err(|_| BAD)?;
        if q.len() < 32 && id.len() <= 128 {
            // ALLOC: 32 bounded hints per journal. Overflow schedules cold recovery.
            q.push(Candidate { rev, until, id });
        } else {
            self.scan.store(true, Ordering::Release)
        }
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Sweep {
    lane: usize,
    after: Option<String>,
    seen: BTreeMap<String, u64>,
    retired: usize,
    next_queue: usize,
    active: bool,
}
impl Sweep {
    fn page(&mut self, c: &Catalog, out: &mut Vec<(usize, Candidate)>) -> BlobResult<usize> {
        let io = versioned::storage(&*c.backing)?;
        // LIST: only a history page can rediscover lost publication hints.
        let page = io.history(&c.journal, self.after.as_deref())?;
        if let Some(last) = self.after.take() {
            self.inspect(c, last, out)?;
        }
        let n = page.len();
        for (i, id) in page.into_iter().enumerate() {
            // Do not remove the pagination marker before fetching its successor.
            if i == 127 {
                self.after = Some(id)
            } else {
                self.inspect(c, id, out)?;
            }
        }
        Ok(n)
    }
    fn inspect(
        &mut self,
        c: &Catalog,
        id: String,
        out: &mut Vec<(usize, Candidate)>,
    ) -> BlobResult<()> {
        let (rev, r) = match c.fetch_version(Some(&id)) {
            Err(BlobError::NotFound) => return Ok(()),
            other => other?,
        };

        let until = if let Some(newer) = self.seen.get_mut(&r.key) {
            if rev >= *newer {
                return Err(BAD);
            }
            std::mem::replace(newer, rev)
        } else if self.seen.len() < 8192 {
            // ALLOC: at most 8192 validated keys across the active sweep.
            self.seen.insert(r.key.clone(), rev);
            return Ok(());
        } else {
            // A skewed lane cannot grow the table indefinitely. A fresh tree lookup
            // proves supersession, conservatively keeping all intermediate pins.
            let (latest, _) = c.trace(c.refresh()?, &r.key)?;
            if latest.prev <= rev {
                return Ok(());
            }
            latest.prev
        };
        out.push((c.lane, Candidate { rev, until, id }));
        Ok(())
    }
    fn advance(&mut self) {
        self.after = None;
        self.seen.clear();
        self.lane = self.lane.saturating_add(1) % WIDE;
    }
}
impl LiveStore {
    pub(super) fn sweep_versions(
        &self,
        manual: bool,
        state: &Control,
    ) -> BlobResult<(usize, usize)> {
        let mut scan = self.sweep.lock().map_err(|_| BAD)?;
        let retired = state.pins.values().filter(|(p, _)| p.is_none()).count();
        if manual {
            // CLI invocations have no resident worker to drain the next page.
            // Use a private scan, taking one finite history per changed lane.
            let mut changed = [false; WIDE];
            versioned::discover(&*self.catalog.backing, self.base(), &mut changed)?;
            let (mut count, mut deleted) = (0usize, 0usize);
            for (c, dirty) in self.lanes.iter().zip(changed) {
                if !dirty {
                    continue;
                }
                let mut pass = Sweep::default();
                loop {
                    // ALLOC: one page of at most 128 versions.
                    let mut batch = Vec::new();
                    count = count.saturating_add(pass.page(c, &mut batch)?);
                    deleted = deleted.saturating_add(self.remove_superseded(&mut batch)?);
                    if pass.after.is_none() {
                        break;
                    }
                }
            }
            return Ok((count, deleted));
        }
        if retired > scan.retired {
            let mut changed = [false; WIDE];
            versioned::discover(&*self.catalog.backing, self.base(), &mut changed)?;
            for (c, dirty) in self.lanes.iter().zip(changed) {
                if dirty {
                    c.versions
                        .as_ref()
                        .ok_or(BAD)?
                        .scan
                        .store(true, Ordering::Release);
                }
            }
            scan.retired = retired;
        }
        let mut count = 0usize;
        // ALLOC: at most 2048 hints plus one 128-entry history page.
        let mut batch = Vec::new();
        for i in (scan.next_queue..WIDE).chain(0..scan.next_queue) {
            let c = &self.lanes[i];
            let h = c.versions.as_ref().ok_or(BAD)?;
            let mut queue = h.queue.lock().map_err(|_| BAD)?;
            if batch.len().saturating_add(queue.len()) > 2048 {
                scan.next_queue = i;
                self.request_collection();
                break;
            }
            batch.extend(queue.drain(..).map(|v| (c.lane, v)));
        }
        count = count.saturating_add(batch.len());
        let result = (|| {
            for _ in 0..WIDE {
                let c = &self.lanes[scan.lane];
                let h = c.versions.as_ref().ok_or(BAD)?;
                if !scan.active && !h.scan.swap(false, Ordering::AcqRel) {
                    scan.lane = scan.lane.saturating_add(1) % WIDE;
                    continue;
                }
                scan.active = true;
                count = count.saturating_add(scan.page(c, &mut batch)?);
                if scan.after.is_none() {
                    scan.active = false;
                    scan.advance();
                }
                break;
            }
            if scan.active
                || self.lanes.iter().any(|c| {
                    c.versions
                        .as_ref()
                        .is_some_and(|v| v.scan.load(Ordering::Acquire))
                })
            {
                self.request_collection();
            }
            let removed = self.remove_superseded(&mut batch)?;
            Ok((count, removed))
        })();
        if result.is_err() {
            for i in batch
                .iter()
                .map(|(i, _)| *i)
                .chain(std::iter::once(scan.lane))
            {
                self.lanes[i]
                    .versions
                    .as_ref()
                    .ok_or(BAD)?
                    .scan
                    .store(true, Ordering::Release);
            }
            scan.active = false;
            scan.advance();
            self.request_collection();
        }
        result
    }
    fn remove_superseded(&self, batch: &mut Vec<(usize, Candidate)>) -> BlobResult<usize> {
        if batch.is_empty() {
            return Ok(0);
        }
        // All superseding versions were committed BEFORE this read. A later
        // reservation always rediscovers heads AFTER its control CAS. An earlier
        // one must appear here as either pending or pinned.
        // The cold page and a publishing host may report the same version.
        batch.sort_unstable_by_key(|(i, v)| (*i, v.rev));
        batch.dedup_by_key(|(i, v)| (*i, v.rev));
        let mut latest = self.catalog.control()?;
        if let Some(p) = &latest.pending
            && !p.active()?
        {
            // Exceptional checkpoint recovery. Fence a delayed finalizer before
            // making any decision that relies on the expired reservation.
            latest.pending = None;
            latest.save(&self.catalog)?;
            latest = self.catalog.control()?;
        }
        let mut removed = 0usize;
        for (i, v) in batch.iter() {
            let c = &self.lanes[*i];
            // A paused pin CAS can still land after local expiry. Only a durable
            // control change can displace that reservation.
            if let Some(p) = &latest.pending
                && v.until > p.floor[*i]
            {
                self.deferred_gc.store(p.expires, Ordering::Release);
                c.versions
                    .as_ref()
                    .ok_or(BAD)?
                    .scan
                    .store(true, Ordering::Release);
                continue;
            }
            if latest.pins.values().any(|(cut, _)| {
                cut.as_ref()
                    .is_some_and(|a| (v.rev..v.until).contains(&a[*i]))
            }) {
                continue;
            }
            versioned::storage(&*c.backing)?.remove(&c.journal, &v.id)?;
            removed = removed.saturating_add(1);
        }
        Ok(removed)
    }
}
