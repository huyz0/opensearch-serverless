//! Peer-assisted cuts. The instant before sending MARK is the pivot.
//! A contiguous journal cannot advance past its pre-pivot revision unless
//! someone occupies the very next slot. A witnessed post-pivot creation of
//! that slot therefore proves the earlier tip even under continuous churn.
use super::*;

const SAMPLE: u8 = 1;
const MARK: u8 = 2;
const REPORT: u8 = 3;
const HEADER: usize = 17;
const ENTRY: usize = 10;

// Only peer handlers serialize with one another. A stalled or abandoned
// round has no admission state and the next sample can replace it.
#[derive(Default)]
pub(super) struct Observer {
    epoch: AtomicU64,
    round: Mutex<Option<([u8; 16], u64)>>,
}
impl Observer {
    pub(super) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
}

// A single writer per local journal updates these fields. The handler
// excludes a second MARK while inspecting first_epoch and first_rev.
// An older in-flight PUT can never become evidence for the new epoch.
#[derive(Default)]
pub(super) struct Evidence {
    pub(super) published: AtomicU64,
    first_epoch: AtomicU64,
    first_rev: AtomicU64,
}

impl Evidence {
    pub(super) fn record(&self, epoch: u64, rev: u64) {
        self.published.store(rev, Ordering::Release);
        if epoch != 0 && self.first_epoch.load(Ordering::Relaxed) != epoch {
            self.first_rev.store(rev, Ordering::Relaxed);
            self.first_epoch.store(epoch, Ordering::Release);
        }
    }
}

fn append(out: &mut Vec<u8>, lane: usize, rev: u64) -> BlobResult<()> {
    if rev != 0 {
        out.extend_from_slice(&u16::try_from(lane).map_err(|_| BAD)?.to_le_bytes());
        out.extend_from_slice(&rev.to_le_bytes());
    }
    Ok(())
}

impl LiveStore {
    /// Answer an authenticated checkpoint request for this wide source.
    /// Responses describe only this process's successful publications.
    ///
    /// # Errors
    /// Malformed message, unsupported layout or competing checkpoint.
    pub fn checkpoint_message(&self, message: &[u8]) -> BlobResult<Vec<u8>> {
        if !self.catalog.wide || self.cut.is_some() || message.len() != HEADER {
            return Err(INVALID);
        }
        let nonce = message[1..].try_into().map_err(|_| BAD)?;
        // ALLOC: one header and one ten-byte entry per locally active journal.
        let mut out = message.to_vec();
        let mut round = self.observer.round.lock().map_err(|_| BAD)?;
        match message[0] {
            SAMPLE if round.is_none_or(|(id, _)| id != nonce) => {
                *round = Some((nonce, 0));
                for c in self.lanes.iter() {
                    append(
                        &mut out,
                        c.lane,
                        c.evidence.published.load(Ordering::Acquire),
                    )?;
                }
            }
            MARK if *round == Some((nonce, 0)) => {
                let epoch = self.observer.epoch().checked_add(1).ok_or(BAD)?;
                self.observer.epoch.store(epoch, Ordering::Release);
                *round = Some((nonce, epoch));
            }
            REPORT if round.is_some_and(|(id, n)| id == nonce && n != 0) => {
                let epoch = self.observer.epoch();
                for c in self.lanes.iter() {
                    if c.evidence.first_epoch.load(Ordering::Acquire) == epoch {
                        append(
                            &mut out,
                            c.lane,
                            c.evidence.first_rev.load(Ordering::Relaxed),
                        )?;
                    }
                }
            }
            _ => return Err(BlobError::Conflict),
        }
        Ok(out)
    }

    /// Capture a wide source using trusted peer exchanges. Broadcast each
    /// request once and feed its replies to the callback before returning.
    /// Silence is safe. Only a matching, successful creation is a witness.
    ///
    /// # Errors
    /// Unsupported layout, conflicting cut, failed storage or invalid scope.
    pub fn fork_with_peers(
        &self,
        name: &str,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        mut exchange: impl FnMut(&[u8], &mut dyn FnMut(&[u8])),
    ) -> BlobResult<()> {
        if !self.catalog.wide || self.cut.is_some() {
            return Err(INVALID);
        }
        if self.catalog.logical {
            return self.logical_fork(name, index, check, true, exchange);
        }
        self.pin(name, index, check, || {
            // ALLOC: two vectors of WIDE revisions, independent of lease count.
            let mut before = Vec::with_capacity(WIDE);
            for c in self.lanes.iter() {
                before.push(c.tip.load(Ordering::Acquire));
            }
            let (msg, mut first, ()) = sample(&mut before, &mut exchange, || Ok(()))?;
            // An authenticated creation of L+1 after MARK already proves
            // the boundary for that journal. Validate only the rest.
            let changed = wide::unproven(&*self.catalog.backing, self.base(), &before, &first)?;
            if !changed.is_empty() {
                // New slots can land during the scan. Ask for just one
                // further sample before rejecting an ambiguous ordering.
                exchange(&msg, &mut |reply| merge(&msg, reply, &mut first));
                if changed
                    .into_iter()
                    .any(|i| before[i].checked_add(1) != Some(first[i]))
                {
                    return Err(BlobError::Conflict);
                }
            }
            Ok(before)
        })
    }
}

// Collect lower bounds before choosing the pivot. Neither protocol
// requires a reply from a particular process for correctness.
pub(super) fn sample<T>(
    lower: &mut [u64],
    exchange: &mut impl FnMut(&[u8], &mut dyn FnMut(&[u8])),
    pivot: impl FnOnce() -> BlobResult<T>,
) -> BlobResult<([u8; HEADER], Vec<u64>, T)> {
    let mut msg = [SAMPLE; HEADER];
    getrandom::fill(&mut msg[1..]).map_err(|_| BlobError::Unavailable)?;
    // ALLOC: one fixed vector of first creations.
    let mut first = vec![0; WIDE];
    exchange(&msg, &mut |reply| merge(&msg, reply, lower));
    let target = pivot()?;
    msg[0] = MARK;
    exchange(&msg, &mut |_| {});
    msg[0] = REPORT;
    exchange(&msg, &mut |reply| merge(&msg, reply, &mut first));
    Ok((msg, first, target))
}

fn merge(msg: &[u8], reply: &[u8], values: &mut [u64]) {
    let Some(body) = reply.strip_prefix(msg) else {
        return;
    };
    if body.len() > WIDE * ENTRY || !body.len().is_multiple_of(ENTRY) {
        return;
    }
    for entry in body.as_chunks::<ENTRY>().0 {
        let lane = usize::from(u16::from_le_bytes([entry[0], entry[1]]));
        let Some(slot) = values.get_mut(lane) else {
            continue;
        };
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&entry[2..]);
        let n = u64::from_le_bytes(bytes);
        if msg[0] == SAMPLE {
            *slot = (*slot).max(n)
        } else if *slot == 0 || n < *slot {
            *slot = n
        }
    }
}
