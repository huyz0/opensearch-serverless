//! A single transition per fork orders attempts without ordering writers.
//! Receipts are volatile. Missing evidence must never become permission.
use super::*;
use std::time::{Duration, Instant};

/// Commands sent through the authenticated checkpoint transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutStep {
    /// Install the same seed decision reader on the current publishers.
    Arm,
    /// Change the seed decision irreversibly from before to after.
    Flip,
    /// Collect successful attempt boundaries after the transition.
    Report,
    /// Release temporary peer state even when the cut was rejected.
    Finish,
}

type Decision = Arc<dyn Fn() -> Option<bool> + Send + Sync>;
const ENTRY: usize = 18;

#[derive(Default)]
struct Receipt {
    lower: AtomicU64,
    upper: AtomicU64,
}

struct Window {
    cookie: [u8; 16],
    id: [u8; 16],
    serial: u64,
    start: Instant,
    read: Decision,
    after: AtomicBool,
    unreachable: AtomicBool,
    slots: Vec<Receipt>,
}

#[derive(Default)]
pub(super) struct Watch {
    // Even when idle. Changed only by administrative requests.
    serial: AtomicU64,
    window: Mutex<Option<Arc<Window>>>,
}

pub(super) struct Attempt(u64, Option<bool>);

impl Watch {
    fn current(&self) -> Option<Arc<Window>> {
        self.window.lock().ok()?.clone()
    }

    pub(super) fn attempt(&self) -> Attempt {
        let n = self.serial.load(Ordering::Acquire);
        if n & 1 == 0 {
            return Attempt(n, None);
        }
        let Some(w) = self.current().filter(|w| w.serial == n) else {
            return Attempt(n, None);
        };
        if w.after.load(Ordering::Acquire) {
            return Attempt(n, Some(true));
        }
        if w.unreachable.load(Ordering::Acquire) {
            return Attempt(n, None);
        }
        // Expiration loses proof only. Never leave an abandoned round
        // making requests on behalf of subsequent publications.
        if w.start.elapsed() > Duration::from_secs(30) {
            self.clear(w.id);
            return Attempt(n, None);
        }
        let bit = (w.read)();
        match bit {
            Some(true) => w.after.store(true, Ordering::Release),
            None => w.unreachable.store(true, Ordering::Release),
            Some(false) => {}
        }
        Attempt(n, bit)
    }

    pub(super) fn committed(&self, attempt: Attempt, lane: usize, rev: u64) {
        if self.serial.load(Ordering::Acquire) & 1 == 0 {
            return;
        }
        if let Some(w) = self.current() {
            let slot = &w.slots[lane];
            if attempt.0 < w.serial || attempt.1 == Some(false) {
                slot.lower.fetch_max(rev, Ordering::Release);
            } else if attempt.1 == Some(true) {
                // Only one local publisher holds this journal's writer lock.
                let _ = slot
                    .upper
                    .compare_exchange(0, rev, Ordering::Release, Ordering::Relaxed);
            }
        }
    }

    fn clear(&self, id: [u8; 16]) {
        if let Ok(mut active) = self.window.lock()
            && active.as_ref().is_some_and(|w| w.id == id)
        {
            *active = None;
            self.serial.fetch_add(1, Ordering::Release);
        }
    }
}

impl Window {
    fn report(&self, sample: Option<&[Arc<Catalog>]>) -> BlobResult<Vec<u8>> {
        // ALLOC: two nonces and at most WIDE sparse receipt pairs.
        let mut out = self.id.to_vec();
        out.extend(self.cookie);
        for (i, s) in self.slots.iter().enumerate() {
            let lo = s
                .lower
                .load(Ordering::Acquire)
                .max(sample.map_or(0, |lanes| {
                    lanes[i].evidence.published.load(Ordering::Acquire)
                }));
            let hi = s.upper.load(Ordering::Acquire);
            if lo != 0 || hi != 0 {
                out.extend(u16::try_from(i).map_err(|_| BAD)?.to_le_bytes());
                out.extend(lo.to_le_bytes());
                out.extend(hi.to_le_bytes());
            }
        }
        Ok(out)
    }
}

impl LiveStore {
    /// Observe a new global fork on a logical source. The trusted callback
    /// reads a single monotone bit on the designated seed, or returns None
    /// on failure. A false response must never be reused for another attempt.
    ///
    /// # Errors
    /// Invalid source, duplicate nonce or unavailable observer.
    pub fn arm_cut(&self, id: [u8; 16], read: Decision) -> BlobResult<Vec<u8>> {
        if !self.catalog.logical || self.cut.is_some() {
            return Err(INVALID);
        }
        // A late arm or a restart must never inherit an acknowledged window.
        let mut cookie = [0; 16];
        getrandom::fill(&mut cookie).map_err(|_| BlobError::Unavailable)?;
        let watch = &self.watch;
        let mut active = watch.window.lock().map_err(|_| BAD)?;
        if active.as_ref().is_some_and(|w| w.id == id) {
            return Err(BlobError::Conflict);
        }
        let serial = (watch.serial.load(Ordering::Acquire) | 1)
            .checked_add(2)
            .ok_or(BAD)?;
        // ALLOC: two atomic revisions per fixed journal.
        let slots = (0..WIDE).map(|_| Receipt::default()).collect();
        // ALLOC: one observer per source, shared by local publishers.
        let w = Arc::new(Window {
            cookie,
            id,
            serial,
            start: Instant::now(),
            read,
            after: AtomicBool::new(false),
            unreachable: AtomicBool::new(false),
            slots,
        });
        *active = Some(w.clone());
        watch.serial.store(serial, Ordering::Release);
        drop(active);
        w.report(Some(&self.lanes))
    }

    /// Report the boundaries for a flipped decision and cache its final value.
    ///
    /// # Errors
    /// Missing round or stale nonce.
    pub fn cut_report(&self, id: [u8; 16]) -> BlobResult<Vec<u8>> {
        let w = self
            .watch
            .current()
            .filter(|w| w.id == id)
            .ok_or(BlobError::Conflict)?;
        w.after.store(true, Ordering::Release);
        w.report(None)
    }

    /// Stop observing this decision without disturbing a newer fork.
    pub fn finish_cut(&self, id: [u8; 16]) {
        self.watch.clear(id)
    }

    /// Capture a causally consistent publication prefix across all journals.
    /// The caller authenticates replies and flips exactly one seed decision.
    ///
    /// # Errors
    /// Unsupported source, incomplete evidence, invalid descriptor or failed IO.
    pub fn fork_global(
        &self,
        name: &str,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        mut exchange: impl FnMut(CutStep, [u8; 16], &mut dyn FnMut(&[u8])) -> BlobResult<()>,
    ) -> BlobResult<()> {
        if !self.catalog.logical || self.cut.is_some() {
            return Err(INVALID);
        }
        self.guarded_fork(name, index, true, check, |reuse| {
            let mut lower = self.lower(reuse)?;
            // ALLOC: at most one post-decision position per journal.
            let mut first = vec![0; WIDE];
            let mut id = [0; 16];
            getrandom::fill(&mut id).map_err(|_| BlobError::Unavailable)?;
            // ALLOC: one 16-byte cookie per acknowledged peer, capped at WIDE.
            let mut armed = std::collections::BTreeSet::new();
            let mut run = |phase, lo: &mut [u64], hi: &mut [u64]| {
                exchange(phase, id, &mut |reply| {
                    merge(id, phase, &mut armed, reply, lo, hi)
                })
            };
            let result = (|| {
                run(CutStep::Arm, &mut lower, &mut first)?;
                run(CutStep::Flip, &mut lower, &mut first)?;
                run(CutStep::Report, &mut lower, &mut first)?;
                let upper = if self.catalog.versions.is_some() {
                    self.discover_tips()?
                } else {
                    wide::scan(
                        &*self.catalog.backing,
                        self.base(),
                        Some((&lower, &first)),
                        true,
                    )?
                };
                let proven = |lo: &[u64], hi: &[u64]| {
                    upper
                        .iter()
                        .enumerate()
                        .all(|(i, n)| *n <= lo[i] || lo[i].checked_add(1) == Some(hi[i]))
                };
                if !proven(&lower, &first) {
                    run(CutStep::Report, &mut lower, &mut first)?;
                    if !proven(&lower, &first) {
                        return Err(BlobError::Conflict);
                    }
                }
                Ok(lower)
            })();
            let _ = exchange(CutStep::Finish, id, &mut |_| {});
            result
        })
    }
}

fn merge(
    id: [u8; 16],
    phase: CutStep,
    armed: &mut std::collections::BTreeSet<[u8; 16]>,
    reply: &[u8],
    lower: &mut [u64],
    first: &mut [u64],
) {
    let Some((cookie, body)) = reply
        .strip_prefix(&id)
        .and_then(|r| r.split_first_chunk::<16>())
    else {
        return;
    };
    let lane = |e: &[u8; ENTRY]| usize::from(u16::from_le_bytes([e[0], e[1]]));
    if body.len() > WIDE * ENTRY
        || !body.len().is_multiple_of(ENTRY)
        || body.as_chunks::<ENTRY>().0.iter().any(|e| lane(e) >= WIDE)
    {
        return;
    }
    // Only an ARM reply received before the seed flips establishes that
    // attempts predating this window also predate the decision.
    match phase {
        CutStep::Arm if armed.len() < WIDE => {
            armed.insert(*cookie);
        }
        CutStep::Report if armed.contains(cookie) => {}
        _ => return,
    }
    for e in body.as_chunks::<ENTRY>().0 {
        let i = lane(e);
        let mut n = [0; 8];
        n.copy_from_slice(&e[2..10]);
        lower[i] = lower[i].max(u64::from_le_bytes(n));
        n.copy_from_slice(&e[10..]);
        let after = u64::from_le_bytes(n);
        if after != 0 && (first[i] == 0 || first[i] > after) {
            first[i] = after
        }
    }
}
