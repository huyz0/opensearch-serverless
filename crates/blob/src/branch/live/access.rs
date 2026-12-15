//! The source owns the admission register. Branch names are never reused.
use super::*;
mod hosts;
mod pages;
fn valid_process(id: &str) -> bool {
    matches!(id.len(), 32 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}
mod supervision;
mod takeover;
pub(super) use supervision::Process;
mod release;
fn valid_token(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub use release::Ticket;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

const LIMIT: usize = 65536;
const OPEN: &str = "open";
const DRAIN: &str = "wait";

/// A source-owned barrier shared by gateways and security configuration writers.
#[derive(Clone)]
pub struct Access {
    deployment: Arc<str>,
    process: Option<Arc<Process>>,
    store: Arc<dyn BlobStore>,
    key: Arc<str>,
    budget: Option<oss_mem::MemoryBudget>,
    checks: Arc<Checks>,
    active: Arc<Mutex<std::sync::Weak<Ticket>>>,
    slots: Arc<AtomicUsize>,
    retries: Arc<Mutex<std::collections::VecDeque<String>>>,
}

impl LiveStore {
    /// The deployment's separate access register, outside the publication journals.
    pub fn access(&self) -> Access {
        let mut a = Access::new(
            self.catalog.backing.clone(),
            &self.catalog.marker,
            self.deployment.clone(),
        );
        a.process = self.process.clone();
        a
    }
}

impl Access {
    /// Stable deployment identity for provisioning termination receipts.
    pub fn deployment_id(&self) -> &str {
        &self.deployment
    }
    pub(super) fn new(store: Arc<dyn BlobStore>, marker: &str, deployment: Arc<str>) -> Self {
        Access {
            deployment,
            process: None,
            store,
            budget: None,
            // ALLOC: one registration slot and one bounded retry queue per gateway.
            active: Arc::default(),
            checks: Arc::default(),
            retries: Arc::default(),
            slots: Arc::default(),
            // ALLOC: bounded source marker with a constant suffix.
            key: format!("{marker}-access").into(),
        }
    }
}

type Batch = std::sync::OnceLock<BlobResult<Arc<Page>>>;

#[derive(Default)]
struct Checks {
    next: Mutex<Arc<Batch>>,
    reading: Mutex<()>,
}

struct Page {
    _reserved: Option<oss_mem::Reservation>,
    generation: u64,
    data: String,
}

impl Page {
    fn open(&self) -> bool {
        self.data.lines().next() == Some(OPEN)
    }
    fn contains(&self, id: &str) -> bool {
        self.data.lines().any(|line| line == id)
    }
    fn remove(&mut self, id: &str) {
        // ALLOC: at most the size of the bounded input page.
        let mut next = String::with_capacity(self.data.len());
        for line in self.data.lines().filter(|line| *line != id) {
            next.push_str(line);
            next.push('\n');
        }
        self.data = next;
    }
    fn idle(&self) -> bool {
        !self.data.lines().any(|s| s.starts_with('+'))
    }
}

fn grant(branch: &str, index: &str, user: &str, write: bool) -> BlobResult<String> {
    root(branch)?;
    let principal = if let Some(id) = user.strip_prefix("api_token:") {
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(INVALID);
        }
        id
    } else {
        user
    };
    for s in [index, principal] {
        if s.is_empty()
            || s.len() > 255
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
        {
            return Err(INVALID);
        }
    }
    // ALLOC: two 255-byte names plus a validated branch and separators.
    Ok(format!(
        "{}:{branch}:{index}:{user}",
        if write { 'w' } else { 'r' }
    ))
}

impl Access {
    /// Charge concurrent register buffers to the gateway's request pool.
    #[must_use]
    pub fn budgeted(mut self, budget: &oss_mem::MemoryBudget) -> Self {
        if let Some(p) = &self.process {
            let _ = p.budget.set(budget.clone());
        }
        self.budget = Some(budget.clone());
        self
    }
    /// Read barrier state without disclosing principals or ownership tokens.
    ///
    /// # Errors
    /// Unavailable or malformed register.
    pub fn status(&self) -> BlobResult<AccessStatus> {
        let page = self.load()?;
        Ok(AccessStatus {
            generation: page.generation,
            phase: match page.data.lines().next() {
                Some(OPEN) => "open",
                Some(DRAIN) => "draining",
                Some(line) if line.starts_with('~') => "grant",
                Some(line) if line.starts_with("?p") => "recovering",
                _ => "exclusive",
            },
            registrations: self.registrations(&page)?,
            overflow: page.contains("spill"),
        })
    }
    /// Finish a stranded drain after the deployment operator has fenced
    /// ALL gateway processes externally. A timeout is never sufficient.
    /// Does not release a policy writer or change any grant.
    ///
    /// # Errors
    /// The observed drain changed, is not draining or storage is unavailable.
    pub fn finish_offline_drain(&self, observed: u64) -> BlobResult<()> {
        let page = self.load()?;
        if observed == 0 || page.generation != observed || page.data.lines().next() != Some(DRAIN) {
            return Err(BlobError::Conflict);
        }
        // ALLOC: one replacement page under the access reservation.
        let mut next = String::with_capacity(page.data.len());
        next.push_str("open\n");
        for line in page
            .data
            .lines()
            .skip(1)
            .filter(|line| !line.starts_with(['+', '@']))
        {
            next.push_str(line);
            next.push('\n');
        }
        match self
            .store
            .swap_register(&self.key, observed, next.as_bytes())?
        {
            SwapOutcome::Applied(_) => Ok(()),
            SwapOutcome::Conflict(_) => Err(BlobError::Conflict),
        }
    }

    fn load(&self) -> BlobResult<Page> {
        self.load_at(&self.key)
    }
    fn load_at(&self, key: &str) -> BlobResult<Page> {
        // The edited value may temporarily coexist with the read page and
        // grow by one record before the final length check.
        let reserved = self
            .budget
            .as_ref()
            .map(|budget| budget.try_reserve(oss_mem::Pool::RequestBodies, 3 * LIMIT))
            .transpose()
            .map_err(|_| BlobError::Unavailable)?;
        // ALLOC: a single bounded access page per call.
        let mut buf = vec![0u8; LIMIT];
        let Some(read) = self.store.read_register(key, &mut buf)? else {
            return Ok(Page {
                _reserved: reserved,
                generation: 0,
                data: "open\n".into(),
            });
        };
        buf.truncate(read.len);
        let data = String::from_utf8(buf).map_err(|_| BAD)?;
        if !data.ends_with('\n')
            || !data.lines().next().is_some_and(|s| {
                matches!(s, OPEN | DRAIN)
                    || policy::grant_record(s).is_ok()
                    || takeover::managed(s)
                    || s.strip_prefix('!').is_some_and(|id| {
                        id.split_once('.').map_or_else(
                            || valid_token(id),
                            |(a, b)| valid_token(a) && valid_process(b),
                        )
                    })
            })
        {
            return Err(BAD);
        }
        Ok(Page {
            _reserved: reserved,
            generation: read.generation,
            data,
        })
    }

    fn update(&self, apply: impl FnMut(&mut Page) -> BlobResult<()>) -> BlobResult<()> {
        self.update_at(&self.key, apply)
    }
    fn update_admission(&self, apply: impl FnMut(&mut Page) -> BlobResult<()>) -> BlobResult<()> {
        self.modify(&self.key, || self.ready_root(), apply)
    }
    fn update_at(
        &self,
        key: &str,
        apply: impl FnMut(&mut Page) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.modify(key, || self.load_at(key), apply)
    }
    fn modify(
        &self,
        key: &str,
        load: impl Fn() -> BlobResult<Page>,
        mut apply: impl FnMut(&mut Page) -> BlobResult<()>,
    ) -> BlobResult<()> {
        for _ in 0..12 {
            let mut page = load()?;
            apply(&mut page)?;
            if page.data.len() > LIMIT {
                return Err(BlobError::Unavailable);
            }
            if let SwapOutcome::Applied(_) =
                self.store
                    .swap_register(key, page.generation, page.data.as_bytes())?
            {
                return Ok(());
            }
        }
        Err(BlobError::Conflict)
    }

    /// Whether a gateway can still release results for its registered operations.
    ///
    /// # Errors
    /// Unreadable or malformed register. Cancel all outstanding operations.
    pub fn accepting(&self) -> BlobResult<bool> {
        let page = self.fresh_page()?;
        let active = self.active.lock().map_err(|_| BAD)?.upgrade();
        let result = match active.as_ref() {
            _ if page.generation == 0 || !page.open() => Ok(false),
            None => Ok(true),
            Some(ticket) => self.registered(&page, &ticket.id),
        };
        // Return the page reservation before a last-ticket release needs it.
        drop(page);
        result
    }

    fn fresh_page(&self) -> BlobResult<Arc<Page>> {
        // Seal a batch BEFORE issuing its GET. Calls arriving during I/O
        // share the next GET, never an answer from before their invocation.
        let batch = self.checks.next.lock().map_err(|_| BAD)?.clone();
        batch
            .get_or_init(|| {
                let _reading = self.checks.reading.lock().map_err(|_| BAD)?;
                // ALLOC: one pending batch and a budgeted page per active group.
                *self.checks.next.lock().map_err(|_| BAD)? = Arc::default();
                self.load().map(Arc::new)
            })
            .clone()
    }

    /// Register an operation before checking current source authorization.
    ///
    /// # Errors
    /// Missing grant, concurrent policy fence, storage error.
    pub fn enter(
        &self,
        branch: &str,
        index: &str,
        user: &str,
        write: bool,
    ) -> BlobResult<Arc<Ticket>> {
        let read = grant(branch, index, user, false)?;
        let edit = grant(branch, index, user, true)?;
        self.join(|page| {
            if page.contains(&edit) || (!write && page.contains(&read)) {
                return Ok(());
            }
            if page.contains("spill") && !page.contains(&read) {
                let (value, _) = self.external(&Self::spill_key(&self.key, &read))?;
                if value == 2 || (value == 1 && !write) {
                    return Ok(());
                }
            }
            Err(BlobError::NotFound)
        })
    }

    /// Share an inline registration check with an authenticated source peer.
    /// Each callback must authenticate the response. Fall back to a fresh
    /// direct read on missing, stale or malformed responses and paged tickets.
    ///
    /// # Errors
    /// Storage, entropy or admission state unavailable.
    pub fn poll_via(&self, send: impl FnOnce(&[u8]) -> Option<Vec<u8>>) -> BlobResult<bool> {
        let slot = self.active.lock().map_err(|_| BAD)?.clone();
        if let Some(ticket) = slot.upgrade()
            && !ticket.id.contains(':')
        {
            // ALLOC: 32 hex characters each for deployment and challenge, one inline ID.
            let request = format!("{}{}{}", self.deployment_id(), token()?, ticket.id);
            drop(ticket);
            let start = Instant::now();
            if let Some(reply) = send(request.as_bytes())
                && start.elapsed() <= Duration::from_millis(50)
                && slot.ptr_eq(&*self.active.lock().map_err(|_| BAD)?)
                && slot.strong_count() != 0
            {
                match reply.strip_prefix(request.as_bytes()) {
                    Some([0]) => return Ok(false),
                    Some([1]) => return Ok(true),
                    _ => {}
                }
            }
        }
        self.accepting()
    }

    /// Answer a trusted peer's cancellation poll for this deployment.
    /// The transport must sign the echoed challenge and verdict together.
    /// This grants no access to source data.
    ///
    /// # Errors
    /// Malformed request, different deployment or unavailable access register.
    pub fn answer_poll(&self, request: &[u8]) -> BlobResult<Vec<u8>> {
        let raw = std::str::from_utf8(request).map_err(|_| INVALID)?;
        let (nonce, id) = raw
            .strip_prefix(self.deployment_id())
            .and_then(|s| s.split_at_checked(32))
            .ok_or(INVALID)?;
        if !valid_token(nonce)
            || !id.starts_with('+')
            || !matches!(id.len(), 23 | 56 | 88)
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'.'))
        {
            return Err(INVALID);
        }
        let page = self.fresh_page()?;
        // ALLOC: validated inline challenge and one verdict byte.
        let mut reply = request.to_vec();
        reply.push(u8::from(page.open() && page.contains(id)));
        Ok(reply)
    }

    /// Register the lifetime of a transport that may buffer authorized output.
    /// The transport receives no data access rights from this registration.
    ///
    /// # Errors
    /// A closed deployment, concurrent change or unavailable store.
    pub fn output(&self) -> BlobResult<Arc<Ticket>> {
        self.join(|_| Ok(()))
    }

    fn join(&self, verify: impl Fn(&Page) -> BlobResult<()>) -> BlobResult<Arc<Ticket>> {
        // A rejected join must never keep a draining ticket alive during I/O.
        let mut slot = self.active.lock().map_err(|_| BAD)?;
        for _ in 0..3 {
            if slot.strong_count() == 0 {
                break;
            }
            let prior = slot.clone();
            drop(slot);
            let page = self.fresh_page()?;
            if !page.open() {
                // Never wait for a drain while holding a prior ticket.
                drop(page);
                self.ready_root()?;
                return Err(BlobError::Unavailable);
            }
            verify(&page)?;
            if let Some(ticket) = prior.upgrade()
                && self.registered(&page, &ticket.id)?
            {
                return Ok(ticket);
            }
            slot = self.active.lock().map_err(|_| BAD)?;
        }
        if slot.strong_count() != 0 {
            return Err(BlobError::Conflict);
        }
        // ALLOC: one random registration shared until the final local permit drops.
        let mut ticket = self.reserve()?;
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| BlobError::Unavailable)?;
        // ALLOC: 128 random bits in 22 unpadded base64 characters plus prefix.
        let id = format!(
            "+{}",
            crate::s3::delete::base64(&nonce).trim_end_matches('=')
        );
        let id = self.tag(id);
        let mut full = false;
        let result = self.update_admission(|page| {
            if !page.open() {
                return Err(BlobError::Unavailable);
            }
            verify(page)?;
            if page.data.len().saturating_add(300) > LIMIT {
                full = true;
                return Err(BlobError::NotFound);
            }
            if page.contains(&id) {
                return Err(BlobError::Conflict);
            }
            ticket.id.clone_from(&id);
            page.data.push_str(&ticket.id);
            page.data.push('\n');
            Ok(())
        });
        if full {
            self.paged_join(&mut ticket, &id, verify)?;
        } else {
            result?
        }
        // ALLOC: one shared handle per registered gateway.
        let ticket = Arc::new(ticket);
        *slot = Arc::downgrade(&ticket);
        Ok(ticket)
    }
}
#[cfg(all(test, feature = "emulator"))]
mod checks;
mod policy;
