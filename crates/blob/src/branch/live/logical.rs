//! A logical cut searches a finite interval on each journal. It never
//! asks a publisher to drain or waits for consecutive equal sweeps.
use super::*;
use std::fmt::Write;

pub(super) const MARKER: &str = "logical-v1:4096";
const LEASE_NS: u64 = 1_800_000_000_000;

pub(super) fn now() -> BlobResult<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| BAD)?
        .as_nanos()
        .try_into()
        .map_err(|_| BAD)
}

pub(super) fn checksum(rev: u64, id: [u8; 16], stamp: u64) -> [u8; 8] {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(rev.to_be_bytes())
        .chain_update(id)
        .chain_update(stamp.to_be_bytes())
        .finalize();
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&digest[..8]);
    bytes
}

// While the cut is being resolved GC can finish its old backlog. Every
// subsequent page either respects the ceiling or fences the reservation.
pub(super) struct Reservation {
    id: String,
    pub(super) expires: u64,
    pub(super) floor: Vec<u64>,
}

impl Reservation {
    pub(super) fn parse(line: &str) -> BlobResult<Option<Self>> {
        if line == "-" {
            return Ok(None);
        }
        let (id, rest) = line.split_once(':').ok_or(BAD)?;
        let (expiry, floor) = rest.split_once(':').ok_or(BAD)?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(BAD);
        }
        Ok(Some(Self {
            // ALLOC: a validated 32 byte operation id.
            id: id.to_owned(),
            expires: expiry.parse().map_err(|_| BAD)?,
            floor: lanes::positions(floor, WIDE)?,
        }))
    }
    pub(super) fn write(value: Option<&Self>, body: &mut String) -> BlobResult<()> {
        if let Some(r) = value {
            write!(body, "{}:{}:", r.id, r.expires).map_err(|_| BAD)?;
            lanes::write_positions(body, &r.floor)?;
            body.push('\n');
        } else {
            body.push_str("-\n");
        }
        Ok(())
    }
    pub(super) fn active(&self) -> BlobResult<bool> {
        Ok(now()? < self.expires)
    }
}

impl Catalog {
    // The timestamp and its checksum follow the legacy 52 byte header.
    // Do not fetch a segment payload or evict the writer's path cache.
    fn read_stamp(&self, rev: u64) -> BlobResult<u64> {
        if self.versions.is_some() {
            return self.record(rev)?.stamp.ok_or(BAD);
        }
        let mut header = [0u8; 68];
        let mut dest = &mut header[..];
        let got = self.backing.get(
            &self.slot(rev),
            ByteRange::From { start: 0, len: 68 },
            &mut [0; 68],
            &mut |chunk: &[u8]| {
                dest.split_off_mut(..chunk.len())
                    .ok_or(BAD)?
                    .copy_from_slice(chunk);
                Ok(())
            },
        )?;
        if got.bytes != 68 {
            return Err(BAD);
        }
        let (_, id) = tree::decode_link(rev, header[..32].try_into().map_err(|_| BAD)?)?;
        let t = u64::from_be_bytes(header[52..60].try_into().map_err(|_| BAD)?);
        if header[60..] != checksum(rev, id, t) {
            return Err(BAD);
        }
        Ok(t)
    }
}

impl LiveStore {
    fn reserve_cut(
        &self,
        name: &str,
        id: &str,
        index: Option<&str>,
        global: bool,
    ) -> BlobResult<Option<(Control, bool)>> {
        for attempt in 0..8 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
            }
            let mut state = self.catalog.control()?;
            let scope = index.unwrap_or_default();
            if let Some((kind, saved)) = state.requests.get(name) {
                if !self.recoverable || *kind != global || saved != scope {
                    return Err(BlobError::Conflict);
                }
                if let Some((Some(_), _)) = state.pins.get(name) {
                    if !state.lifetimes.get(name).ok_or(BAD)?.open(now()?) {
                        return Err(BlobError::Conflict);
                    }
                    return Ok(None);
                }
            } else if self.recoverable {
                // ALLOC: two validated names, persisted with the reservation.
                state
                    .requests
                    .insert(name.to_owned(), (global, scope.to_owned()));
            }
            if state.pins.contains_key(name)
                || state
                    .pending
                    .as_ref()
                    .is_some_and(|r| r.active().unwrap_or(true))
            {
                return Err(BlobError::Conflict);
            }
            state.pending = Some(Reservation {
                // ALLOC: one random 32 byte operation id.
                id: id.to_owned(),
                expires: now()?.checked_add(LEASE_NS).ok_or(BAD)?,
                floor: self
                    .lanes
                    .iter()
                    .map(|c| c.tip.load(Ordering::Acquire))
                    // ALLOC: WIDE journal positions, independent of index count.
                    .collect(),
            });
            let unchanged = self.opened_generation == state.generation;
            match state.save(&self.catalog) {
                Err(BlobError::Conflict) => continue,
                result => return result.map(|()| Some((state, unchanged))),
            }
        }
        Err(BlobError::Conflict)
    }

    pub(super) fn logical_fork(
        &self,
        name: &str,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        peers: bool,
        exchange: impl FnMut(&[u8], &mut dyn FnMut(&[u8])),
    ) -> BlobResult<()> {
        self.guarded_fork(name, index, false, check, |unchanged| {
            self.resolve(peers && unchanged, exchange)
        })
    }

    pub(super) fn guarded_fork(
        &self,
        name: &str,
        index: Option<&str>,
        global: bool,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        capture: impl FnOnce(bool) -> BlobResult<Vec<u64>>,
    ) -> BlobResult<()> {
        root(name)?;
        validate(self.base(), index)?;
        let id = token()?;
        let Some((mut state, unchanged)) = self.reserve_cut(name, &id, index, global)? else {
            return Ok(());
        };
        let result = capture(unchanged).and_then(|cut| {
            self.check_descriptor(index, check, &cut)?;
            Ok(cut)
        });
        // Cursor movement can race either CAS. Only rebase the pin, never
        // recapture its timestamp or invoke the descriptor callback twice.
        for attempt in 0..8 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
            }
            let r = state
                .pending
                .take()
                .filter(|r| r.id == id)
                .ok_or(BlobError::Conflict)?;
            if !r.active()? {
                return Err(BlobError::Conflict);
            }
            if matches!(
                &result,
                Err(BlobError::InvalidArgument(_) | BlobError::NotFound)
            ) {
                state.requests.remove(name);
            }
            if let Ok(cut) = &result {
                if self.recoverable {
                    // ALLOC: validated branch name, bounded by control capacity.
                    state
                        .lifetimes
                        .insert(name.to_owned(), lifetime::Life::default());
                }
                // ALLOC: two validated names and one WIDE cut.
                state.pins.insert(
                    name.to_owned(),
                    (Some(cut.clone()), index.unwrap_or("").to_owned()),
                );
            }
            match state.save(&self.catalog) {
                Err(BlobError::Conflict) => state = self.catalog.control()?,
                saved => {
                    saved?;
                    return result.map(|_| ());
                }
            }
        }
        Err(BlobError::Conflict)
    }

    pub(super) fn lower(&self, reuse: bool) -> BlobResult<Vec<u64>> {
        // Only reuse the opening sweep if no GC fence intervened.
        Ok(if self.catalog.versions.is_some() {
            self.discover_tips()?
        } else if reuse {
            self.lanes
                .iter()
                .map(|c| c.tip.load(Ordering::Acquire))
                // ALLOC: one occupied lower bound per durable journal.
                .collect()
        } else {
            wide::discover(&*self.catalog.backing, self.base())?
        })
    }
    fn resolve(
        &self,
        reuse: bool,
        mut exchange: impl FnMut(&[u8], &mut dyn FnMut(&[u8])),
    ) -> BlobResult<Vec<u64>> {
        let backing = &*self.catalog.backing;
        let mut lower = self.lower(reuse)?;
        let (_, first, target) = checkpoint::sample(&mut lower, &mut exchange, now)?;
        let upper = if self.catalog.versions.is_some() {
            self.discover_tips()?
        } else {
            wide::scan(backing, self.base(), Some((&lower, &first)), true)?
        };
        if upper == lower {
            // Every lower bound was sampled before the pivot. An unchanged
            // tip or a witnessed first successor proves the common boundary.
            return Ok(lower);
        }
        // A timestamp cannot order a pack and its dependent manifest on
        // different hosts. Confirm the entire upper sweep after it finishes.
        // Equal monotone vectors prove a cut between the two observations.
        if upper.iter().zip(&lower).any(|(hi, lo)| hi < lo) {
            return Err(BAD);
        }
        let mut occupied = upper.iter().enumerate().filter(|(_, n)| **n != 0);
        let first_lane = occupied.next().ok_or(BAD)?.0;
        let single = occupied.next().is_none()
            && self.catalog.versions.is_none()
            && wide::sole(backing, self.base(), first_lane)?;
        if !single {
            let confirmed = self.discover_tips()?;
            if upper.iter().zip(&confirmed).any(|(hi, now)| now < hi) {
                return Err(BAD);
            }
            if confirmed.iter().filter(|&&n| n != 0).take(2).count() > 1 {
                return if confirmed == upper {
                    Ok(upper)
                } else {
                    Err(BlobError::Conflict)
                };
            }
        }
        // All other journals remained empty through the upper sweep. Any
        // prefix of this sole journal has its dependencies in the same lane.
        for (i, lo) in lower.iter_mut().enumerate() {
            let mut hi = upper[i];
            // The lower prefix predates the sample. Anything beyond the
            // upper sample stays on the source, including delayed uploads.
            while *lo < hi {
                let mid = lo.saturating_add(1).midpoint(hi);
                let time = self.lanes[i].read_stamp(mid)?;
                if time <= target {
                    *lo = mid
                } else {
                    hi = mid.saturating_sub(1)
                }
            }
        }
        Ok(lower)
    }
}

#[cfg(all(test, feature = "emulator"))]
#[test]
fn expired_reservation_must_displace_a_paused_finalizer() {
    let e = Arc::new(crate::Emulator::new(16 << 20, 4));
    LiveStore::initialize_versioned(&*e, "main/").unwrap();
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    let k = "main/indices/logs";
    let SwapOutcome::Applied(g) = s.create_register(k, b"old").unwrap() else {
        panic!()
    };
    let mut state = s.catalog.control().unwrap();
    state.pending = Some(Reservation {
        id: token().unwrap(),
        expires: 1,
        // ALLOC: one test vector of WIDE positions.
        floor: vec![0; WIDE],
    });
    state.save(&s.catalog).unwrap();
    state.pending = None;
    state.pins.insert(
        // ALLOC: one literal test name and an empty scope.
        "paused".to_owned(),
        (Some(s.discover_tips().unwrap()), String::new()),
    );
    s.swap_register(k, g, b"new").unwrap();
    let before = e.meter().count(crate::S3Op::Put);
    assert_eq!(s.collect_observed().unwrap().1, 1);
    assert_eq!(e.meter().count(crate::S3Op::Put) - before, 1);
    assert_eq!(state.save(&s.catalog), Err(BlobError::Conflict));
    assert!(s.mount("paused").is_err());
}
