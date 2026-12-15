//! Durable admission and drain fences for recoverable logical branches.
use super::*;
use std::time::{Duration, Instant};

const GRANT: Duration = Duration::from_secs(15);
pub(super) type Lifetimes = std::collections::BTreeMap<String, Life>;

#[derive(Default)]
pub(super) struct Life {
    pub(super) until: u64,
    pub(super) closed: bool,
    pub(super) purged: bool,
    pub(super) sessions: std::collections::BTreeSet<String>,
}
impl Life {
    pub(super) fn parse(record: &str, all: &mut Lifetimes) -> BlobResult<()> {
        let mut parts = record.split(':');
        let name = parts.next().ok_or(BAD)?;
        root(name)?;
        let until = parts.next().ok_or(BAD)?.parse().map_err(|_| BAD)?;
        let (closed, purged) = match parts.next() {
            Some("0") => (false, false),
            Some("1") => (true, false),
            Some("2") => (true, true),
            _ => return Err(BAD),
        };
        let mut life = Self {
            until,
            closed,
            purged,
            ..Self::default()
        };
        for id in parts {
            // ALLOC: 32-byte session IDs with an optional child identity in one bounded control register.
            if !matches!(id.len(), 32 | 64 | 96)
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
                || !life.sessions.insert(id.to_owned())
            {
                return Err(BAD);
            }
        }
        // ALLOC: validated name from the bounded control register.
        if all.insert(name.to_owned(), life).is_some() {
            return Err(BAD);
        }
        Ok(())
    }
    pub(super) fn write(&self, body: &mut String, name: &str) -> BlobResult<()> {
        use std::fmt::Write;
        write!(
            body,
            "!:{name}:{:020}:{}",
            self.until,
            if self.purged {
                2
            } else {
                u8::from(self.closed)
            }
        )
        .map_err(|_| BAD)?;
        for id in &self.sessions {
            write!(body, ":{id}").map_err(|_| BAD)?;
        }
        body.push('\n');
        Ok(())
    }
    pub(super) fn open(&self, now: u64) -> bool {
        !self.closed && (self.until == 0 || self.until > now)
    }
}

impl Control {
    pub(super) fn close(&mut self, name: &str) -> BlobResult<()> {
        if let Some(life) = self.lifetimes.get_mut(name) {
            life.closed = true;
            // A paused process may still own an outstanding storage operation.
            // Expiry denies renewal but cannot prove that operation has returned.
            if !life.sessions.is_empty() {
                return Ok(());
            }
        }
        if let Some(cut) = self.pins.get_mut(name).ok_or(BlobError::NotFound)?.0.take() {
            for (cursor, rev) in self.cursor.iter_mut().zip(cut) {
                *cursor = (*cursor).min(rev);
            }
        }
        Ok(())
    }
    pub(super) fn purge_candidate(&self) -> Option<&str> {
        self.lifetimes
            .iter()
            .find(|(n, l)| {
                l.closed
                    && !l.purged
                    && l.sessions.is_empty()
                    && matches!(self.pins.get(*n), Some((None, _)))
            })
            .map(|(n, _)| n.as_str())
    }
    pub(super) fn wake(&self) -> u64 {
        self.lifetimes
            .values()
            .filter(|l| !l.closed && l.until != 0)
            .map(|l| l.until)
            .min()
            .unwrap_or_default()
    }
}

pub(in crate::branch) struct Session {
    catalog: Arc<Catalog>,
    name: String,
    id: String,
    grant: Mutex<(Instant, u64)>,
    until: AtomicU64,
}
impl Session {
    pub(super) fn enter(
        c: &Arc<Catalog>,
        state: &mut Control,
        name: &str,
        process: Option<&str>,
    ) -> BlobResult<Option<Arc<Self>>> {
        let Some(life) = state.lifetimes.get_mut(name) else {
            return Ok(None);
        };
        let start = Instant::now();
        let now = logical::now()?;
        if !life.open(now) {
            return Err(BlobError::NotFound);
        }
        let until = life.until;
        let mut id = token()?;
        if let Some(child) = process {
            id.push_str(child);
        }
        // ALLOC: one random session ID and bounded name per mounted view.
        if !life.sessions.insert(id.clone()) {
            return Err(BlobError::Conflict);
        }
        let session = Arc::new(Self {
            catalog: c.clone(),
            // ALLOC: one validated branch name per mount.
            name: name.to_owned(),
            id,
            grant: Mutex::new((start, now)),
            until: AtomicU64::new(until),
        });
        // Install the release guard before the conditional write. An ambiguous
        // result must reconcile this exact ID even if no mount is returned.
        state.save(c)?;
        session.check()?;
        Ok(Some(session))
    }
    pub(in crate::branch) fn check(&self) -> BlobResult<()> {
        let mut guard = self.grant.lock().map_err(|_| BAD)?;
        let start = Instant::now();
        let now = logical::now()?;
        let until = self.until.load(Ordering::Relaxed);
        if until != 0 && now >= until {
            return Err(BlobError::NotFound);
        }
        if now < guard.1 {
            return Err(BlobError::Unavailable);
        }
        if guard.0.elapsed() < GRANT && u128::from(now.saturating_sub(guard.1)) < GRANT.as_nanos() {
            return Ok(());
        }
        let state = self.catalog.control()?;
        let end = logical::now()?;
        let life = state.lifetimes.get(&self.name).ok_or(BAD)?;
        if !life.open(end) || !life.sessions.contains(&self.id) {
            return Err(BlobError::NotFound);
        }
        if end < now
            || start.elapsed() >= GRANT
            || u128::from(end.saturating_sub(now)) >= GRANT.as_nanos()
        {
            return Err(BlobError::Unavailable);
        }
        self.until.store(life.until, Ordering::Relaxed);
        *guard = (start, now);
        Ok(())
    }
    fn leave(&self) -> BlobResult<()> {
        for _ in 0..8 {
            let mut state = self.catalog.control()?;
            let life = state.lifetimes.get_mut(&self.name).ok_or(BAD)?;
            if !life.sessions.remove(&self.id) {
                return Ok(());
            }
            if !life.open(logical::now()?) {
                state.close(&self.name)?;
            }
            match state.save(&self.catalog) {
                Err(BlobError::Conflict) => continue,
                other => return other,
            }
        }
        Err(BlobError::Conflict)
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        // A failed release retains protection. Never decrement another mount.
        let _ = self.leave();
    }
}

impl LiveStore {
    /// Set an absolute Unix second deadline on a recoverable branch.
    /// Deadlines can only be shortened.
    ///
    /// # Errors
    /// Missing branch, invalid deadline, concurrent change or storage failure.
    pub fn expire_at(&self, name: &str, seconds: u64) -> BlobResult<()> {
        let mut state = self.catalog.control()?;
        let life = state.lifetimes.get_mut(name).ok_or(BlobError::NotFound)?;
        let until = seconds.checked_mul(1_000_000_000).ok_or(INVALID)?;
        if until == 0 || life.closed || (life.until != 0 && until > life.until) {
            return Err(INVALID);
        }
        life.until = until;
        if !life.open(logical::now()?) {
            state.close(name)?;
        }
        state.save(&self.catalog)?;
        self.observe_drains(&state)?;
        self.expiry_due.store(state.wake(), Ordering::Release);
        self.request_collection();
        Ok(())
    }

    /// Close due branches discovered at startup or on a catalog refresh.
    ///
    /// # Errors
    /// Clock, catalog or concurrent update failures retain protection.
    pub fn expire_due(&self) -> BlobResult<()> {
        let due = self.expiry_due.load(Ordering::Acquire);
        if due == 0 || logical::now()? < due {
            return Ok(());
        }
        let mut state = self.catalog.control()?;
        let now = logical::now()?;
        // ALLOC: at most one validated name per bounded registry entry.
        let names: Vec<_> = state
            .lifetimes
            .iter()
            .filter(|(_, l)| !l.closed && !l.open(now))
            .map(|(n, _)| n.clone())
            // ALLOC: one entry per due branch in the bounded register.
            .collect();
        if !names.is_empty() {
            for name in names {
                state.close(&name)?;
            }
            state.save(&self.catalog)?;
            self.observe_drains(&state)?;
            self.request_collection();
        }
        self.expiry_due.store(state.wake(), Ordering::Release);
        Ok(())
    }
}

pub(super) type Drains = std::collections::BTreeMap<String, Instant>;

pub(super) fn observed(state: &Control) -> Drains {
    let mut timers = Drains::new();
    for (name, life) in &state.lifetimes {
        if life.closed && !life.sessions.is_empty() {
            // ALLOC: one validated name per closing branch in the control register.
            timers.insert(name.clone(), Instant::now());
        }
    }
    timers
}

impl LiveStore {
    pub(super) fn observe_drains(&self, state: &Control) -> BlobResult<()> {
        let mut timers = self.drains.lock().map_err(|_| BAD)?;
        let mut current = observed(state);
        for (name, since) in &mut current {
            if let Some(earlier) = timers.get(name) {
                *since = *earlier;
            }
        }
        *timers = current;
        Ok(())
    }

    /// Reap closed mounts only after one full grant plus a deployment-enforced
    /// upper bound on outstanding operations, suspension and clock error.
    /// Zero disables forced release. Restart starts the entire wait afresh.
    ///
    /// # Errors
    /// A conflicting catalog change or storage failure requires another pass.
    pub fn reap_closed(&self, bound_seconds: u64) -> BlobResult<()> {
        if bound_seconds == 0 {
            return Ok(());
        }
        let window = GRANT.saturating_add(Duration::from_secs(bound_seconds));
        let due = |since: &Instant| since.elapsed() >= window;
        if !self.drains.lock().map_err(|_| BAD)?.values().any(due) {
            return Ok(());
        }
        let mut state = self.catalog.control()?;
        self.observe_drains(&state)?;
        let mut changed = false;
        {
            let timers = self.drains.lock().map_err(|_| BAD)?;
            for (name, since) in timers.iter() {
                if due(since)
                    && let Some(life) = state.lifetimes.get_mut(name)
                    && life.closed
                    && !life.sessions.is_empty()
                {
                    life.sessions.clear();
                    state.close(name)?;
                    changed = true;
                }
            }
        }
        if changed {
            state.save(&self.catalog)?;
            self.request_collection();
            self.observe_drains(&state)?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "emulator"))]
mod checks {
    use super::*;

    #[test]
    fn renewal_rechecks_membership_and_never_extends_a_closed_grant() {
        let e = Arc::new(crate::Emulator::new(32 << 20, 21));
        LiveStore::initialize_logical(&*e, "main/").unwrap();
        let source = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
        source.fork("dev", None, |_| panic!()).unwrap();
        let mut state = source.catalog.control().unwrap();
        let session = Session::enter(&source.catalog, &mut state, "dev", None)
            .unwrap()
            .unwrap();
        let renew = || {
            session.grant.lock().unwrap().0 = Instant::now().checked_sub(GRANT).unwrap();
            session.check()
        };
        let before = e.meter().total();
        session.check().unwrap();
        assert_eq!(e.meter().total(), before);
        session.grant.lock().unwrap().1 = u64::MAX;
        assert_eq!(session.check(), Err(BlobError::Unavailable));
        session.grant.lock().unwrap().1 = 0;
        e.fail_next(crate::S3Op::Get, 1);
        assert_eq!(renew(), Err(BlobError::Unavailable));
        renew().unwrap();
        source.retire("dev").unwrap();
        assert_eq!(renew(), Err(BlobError::NotFound));
        assert!(source.catalog.control().unwrap().pins["dev"].0.is_some());
        session.leave().unwrap();
        session.leave().unwrap();
        assert!(source.catalog.control().unwrap().pins["dev"].0.is_none());
    }

    #[test]
    fn due_expiry_and_reaping_restart_from_durable_closure() {
        let e = Arc::new(crate::Emulator::new(32 << 20, 81));
        LiveStore::initialize_logical(&*e, "main/").unwrap();
        let source = LiveStore::open(e.clone(), "main/").unwrap().recoverable();
        source.fork("dev", None, |_| panic!()).unwrap();
        let held = source.mount("dev").unwrap();
        let mut state = source.catalog.control().unwrap();
        state.lifetimes.get_mut("dev").unwrap().until = 1;
        state.save(&source.catalog).unwrap();
        let peer = LiveStore::open(e.clone(), "main/").unwrap();
        peer.expire_due().unwrap();
        let state = peer.catalog.control().unwrap();
        assert!(state.lifetimes["dev"].closed);
        assert!(state.pins["dev"].0.is_some());
        let since = Instant::now().checked_sub(Duration::from_secs(20)).unwrap();
        *peer.drains.lock().unwrap().get_mut("dev").unwrap() = since;
        let restarted = LiveStore::open(e.clone(), "main/").unwrap();
        let n = e.meter().total();
        restarted.reap_closed(1).unwrap();
        peer.reap_closed(0).unwrap();
        assert_eq!(e.meter().total(), n);
        e.fail_next(crate::S3Op::Put, 1);
        assert!(peer.reap_closed(1).is_err());
        assert!(peer.catalog.control().unwrap().pins["dev"].0.is_some());
        peer.reap_closed(1).unwrap();
        assert!(peer.catalog.control().unwrap().pins["dev"].0.is_none());
        assert!(peer.take_dirty());
        drop(held);
    }

    #[test]
    fn inconsistent_lifetimes_and_requests_cannot_restore_a_pin() {
        let e = crate::Emulator::new(8 << 20, 89);
        LiveStore::initialize_logical(&e, "main/").unwrap();
        let key = "main/branch-live-v1";
        // ALLOC: one bounded catalog fixture and a short invalid suffix.
        let mut body = vec![0; CONTROL_LIMIT];
        let read = e.read_register(key, &mut body).unwrap().unwrap();
        let mut generation = read.generation;
        for bad in [
            "!:dev:0:9\n",
            "!:dev:0:0:invalid\n",
            "!:dev:0:0\n!:dev:0:0\n",
            "!:dev:0:0\n",
            "@:dev:true:\n@:dev:true:\n",
            "@:dev:true:logs\ndev:-:other\n",
            "@:dev:true:\ndev:-:\n",
        ] {
            body.truncate(read.len);
            body.extend_from_slice(bad.as_bytes());
            let SwapOutcome::Applied(g) = e.swap_register(key, generation, &body).unwrap() else {
                panic!()
            };
            generation = g;
            assert!(Control::load(&e, key).is_err(), "{bad}");
        }
    }
}
