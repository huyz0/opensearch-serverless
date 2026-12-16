//! The parent owns the child handle. A completed wait permits exact child reclamation.
use super::*;
use std::process::{Command, ExitStatus};

const CHILD: &str = "OSS_BRANCH_CHILD_INCARNATION";
// Security markers are at most 384 KiB, settings at most 256 KiB.
const REDO: usize = 400 * 1024;

pub(in crate::branch::live) struct Process {
    pub(in crate::branch::live) id: String,
    serial: Mutex<Writer>,
    pub(super) budget: std::sync::OnceLock<oss_mem::MemoryBudget>,
}

// Prevent a suspended handler from borrowing a later fence on this
// process, even after another peer has finished its recorded operation.
#[derive(Default)]
struct Writer {
    owner: Option<String>,
    uncertain: bool,
    armed: bool,
}
impl Process {
    pub(super) fn claim(&self, id: &str) -> BlobResult<()> {
        let mut local = self.serial.lock().map_err(|_| BAD)?;
        if local.owner.is_some() {
            return Err(BlobError::Conflict);
        }
        // ALLOC: one bounded policy owner per source.
        local.owner = Some(id.to_owned());
        local.uncertain = false;
        local.armed = false;
        Ok(())
    }
    pub(super) fn arm(&self, id: &str) -> BlobResult<()> {
        let mut local = self.serial.lock().map_err(|_| BAD)?;
        if local.owner.as_deref() != Some(id) {
            return Err(BlobError::Denied);
        }
        local.armed = true;
        Ok(())
    }
    pub(super) fn finished(&self, id: &str) {
        if let Ok(mut local) = self.serial.lock()
            && local.owner.as_deref() == Some(id)
        {
            local.owner = None
        }
    }
}
fn child() -> BlobResult<Option<Arc<Process>>> {
    match std::env::var(CHILD) {
        Err(std::env::VarError::NotPresent) => Ok(None),
        // ALLOC: one random identity and lock per supervised mount.
        Ok(id) if valid_process(&id) => Ok(Some(Arc::new(Process {
            id,
            serial: Mutex::default(),
            budget: std::sync::OnceLock::new(),
        }))),
        _ => Err(INVALID),
    }
}
fn policy(relative: &str) -> bool {
    relative == "cluster/config/settings"
        || relative.starts_with("security/")
        || (relative.starts_with("shards/security/") && relative.ends_with("/_version"))
}

impl LiveStore {
    /// Whether policy updates require the supervised recovery protocol.
    pub fn is_supervised(&self) -> bool {
        self.process.is_some()
    }

    /// Attach this source or gateway to its launching supervisor, if present.
    ///
    /// # Errors
    /// Invalid supervisor identity.
    pub fn supervised(mut self) -> BlobResult<Self> {
        self.process = child()?;
        Ok(self)
    }
    // A protected marker must keep a generation. Deleting it would
    // make a delayed conditional creation valid again.
    pub(in crate::branch::live) fn check_unconditional(&self, key: &str) -> BlobResult<()> {
        if self.process.is_some()
            && self.policy_key(key)
            && !key
                .rsplit('/')
                .next()
                .is_some_and(|name| name.starts_with("blob-"))
        {
            return Err(BlobError::Denied);
        }
        Ok(())
    }

    // A losing DocSet writer normally drops its fresh content. A helper
    // could already have committed the marker referencing those bytes.
    pub(in crate::branch::live) fn check_cleanup(&self, key: &str) -> BlobResult<()> {
        self.check_unconditional(key)?;
        if let Some(proc) = &self.process
            && let Some(relative) = key.strip_prefix(self.base())
            && (relative.starts_with("security/") || relative.starts_with("shards/security/"))
            && relative.contains("/blob-")
        {
            let local = proc.serial.lock().map_err(|_| BAD)?;
            if !local.armed || local.uncertain || local.owner.is_none() {
                return Err(BlobError::Denied);
            }
        }
        Ok(())
    }
    pub(in crate::branch::live) fn policy_key(&self, key: &str) -> bool {
        key.strip_prefix(self.base()).is_some_and(policy)
    }
}

impl Access {
    /// Attach a grant command to its launching supervisor, if present.
    ///
    /// # Errors
    /// Invalid supervisor identity.
    pub fn supervised(mut self) -> BlobResult<Self> {
        self.process = child()?;
        Ok(self)
    }
    pub(super) fn tag(&self, mut id: String) -> String {
        if let Some(proc) = &self.process {
            id.push('.');
            id.push_str(&proc.id);
        }
        id
    }

    /// Launch one trusted node or grant command. Do not forward the child
    /// identity to descendants. Wait for termination before retiring its IDs.
    ///
    /// # Errors
    /// Launch, entropy or wait failure. Storage faults retry with backoff.
    pub fn supervise(&self, command: &mut Command) -> BlobResult<ExitStatus> {
        self.run_child(command, &token()?)
    }

    pub(super) fn run_child(&self, command: &mut Command, id: &str) -> BlobResult<ExitStatus> {
        let status = command
            .env(CHILD, id)
            .status()
            .map_err(|_| BlobError::Unavailable)?;
        self.retry_recovery(|| self.retire_child(id))?;
        Ok(status)
    }

    pub(super) fn retry_recovery<T>(
        &self,
        mut recover: impl FnMut() -> BlobResult<T>,
    ) -> BlobResult<T> {
        let mut delay = Duration::from_millis(50);
        loop {
            match recover() {
                Ok(value) => return Ok(value),
                Err(BlobError::Conflict | BlobError::Throttled | BlobError::Unavailable) => {
                    std::thread::sleep(delay);
                    delay = delay.saturating_mul(2).min(Duration::from_secs(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn retire_child(&self, id: &str) -> BlobResult<()> {
        self.retire_matching(|candidate| candidate == id)
    }
    pub(super) fn retire_matching(&self, matches: impl Fn(&str) -> bool) -> BlobResult<()> {
        let mine = |line: &str| {
            line.split(':')
                .next()
                .and_then(|s| s.split_once('.'))
                .is_some_and(|(_, suffix)| matches(suffix))
        };
        // Advance even unchanged generations to defeat delayed registrations
        // already sent before the kernel reported exit.
        let scrub = |page: &mut Page| {
            // ALLOC: one replacement under the existing page reservation.
            let mut next = String::with_capacity(page.data.len());
            for line in page.data.lines() {
                if !(line.starts_with('+') && mine(line)) {
                    next.push_str(line);
                    next.push('\n');
                }
            }
            page.data = next;
            Ok(())
        };
        self.update(scrub)?;
        let root = self.load()?;
        let (epoch, max) = root.directory()?;
        for n in 1..=max {
            self.update_at(&self.page_key(epoch, n), scrub)?;
        }
        let owner = root.data.lines().next().ok_or(BAD)?;
        if takeover::managed(owner) && mine(owner) {
            self.finish_owner(owner)?;
        } else if owner.starts_with('!') && mine(owner) {
            self.settle(owner)?;
            self.update(|p| {
                if p.data.lines().next() != Some(owner) {
                    return Err(BlobError::Conflict);
                }
                p.data.replace_range(..owner.len(), DRAIN);
                Ok(())
            })?;
        }
        drop(root);
        self.help_drain()?;
        let marker = self.key.strip_suffix("-access").ok_or(BAD)?;
        let mut state = Control::load(self.store.as_ref(), marker)?;
        // Fence in-flight mount CAS operations as well as established sessions.
        if !state.lifetimes.is_empty() {
            let now = logical::now()?;
            // ALLOC: at most one name per closed branch in the bounded control register.
            let mut closed = Vec::new();
            for (name, life) in &mut state.lifetimes {
                let before = life.sessions.len();
                life.sessions
                    .retain(|session| !session.get(32..).is_some_and(&matches));
                if before != 0 && life.sessions.is_empty() && !life.open(now) {
                    // ALLOC: only names of branches losing the final session.
                    closed.push(name.clone());
                }
            }
            for name in closed {
                state.close(&name)?;
            }
            state.persist(self.store.as_ref(), marker)?;
        }
        Ok(())
    }

    pub(super) fn redo_key(&self) -> String {
        // ALLOC: one deployment key plus fixed suffix.
        format!("{}-policy", self.key)
    }

    // A single redo slot is reused under the exclusive owner. Replay before
    // reuse also resolves an ambiguous previous response in the same request.
    pub(in crate::branch::live) fn policy_swap(
        &self,
        key: &str,
        target: &dyn BlobStore,
        expected: u64,
        value: &[u8],
        apply: impl FnOnce() -> BlobResult<SwapOutcome>,
    ) -> BlobResult<SwapOutcome> {
        let Some(proc) = &self.process else {
            return apply();
        };
        let mut local = proc.serial.lock().map_err(|_| BAD)?;
        if !local.armed {
            return Err(BlobError::Denied);
        }
        let was_uncertain = local.uncertain;
        local.uncertain = true;
        let owner = local.owner.as_deref().ok_or(BlobError::Denied)?;
        // Capture the slot generation first. A peer closes admission to
        // new intents and then changes this generation before reopening.
        let prior = self.settle(owner)?;
        if self.load()?.data.lines().next() != Some(owner) {
            return Err(BlobError::Denied);
        }
        let _reserved = self.reserve_redo()?;
        if key.contains('\n') || key.len().saturating_add(value.len()).saturating_add(128) > REDO {
            return Err(INVALID);
        }
        if expected != 0 {
            // ALLOC: one target validation read within the redo reservation.
            let mut current = vec![0; REDO];
            let generation = target
                .read_register(key, &mut current)?
                .map_or(0, |r| r.generation);
            if expected != generation {
                return Ok(SwapOutcome::Conflict(Some(generation)));
            }
        }
        // ALLOC: a single conditional write, bounded by REDO.
        let mut redo =
            Vec::with_capacity(key.len().saturating_add(value.len()).saturating_add(128));
        redo.extend_from_slice(owner.as_bytes());
        redo.push(b'\n');
        redo.extend_from_slice(key.as_bytes());
        redo.push(b'\n');
        redo.extend_from_slice(&expected.to_le_bytes());
        redo.extend_from_slice(value);
        if !matches!(
            self.store.swap_register(&self.redo_key(), prior, &redo)?,
            SwapOutcome::Applied(_)
        ) {
            return Err(BlobError::Conflict);
        }
        let outcome = apply()?;
        if matches!(outcome, SwapOutcome::Applied(_)) {
            local.uncertain = was_uncertain;
        }
        Ok(outcome)
    }

    fn reserve_redo(&self) -> BlobResult<Option<oss_mem::Reservation>> {
        // A gateway may help a supervised source without a local writer.
        self.budget
            .as_ref()
            .or_else(|| self.process.as_ref().and_then(|p| p.budget.get()))
            .map(|b| b.try_reserve(oss_mem::Pool::RequestBodies, REDO.saturating_mul(2)))
            .transpose()
            .map_err(|_| BlobError::Unavailable)
    }
    pub(super) fn settle(&self, owner: &str) -> BlobResult<u64> {
        let _reserved = self.reserve_redo()?;
        // ALLOC: a single reusable marker slot per exclusive policy change.
        let mut buf = vec![0; REDO];
        let Some(read) = self.store.read_register(&self.redo_key(), &mut buf)? else {
            return Ok(0);
        };
        let mut parts = buf[..read.len].splitn(3, |b| *b == b'\n');
        if parts.next() != Some(owner.as_bytes()) {
            return Ok(read.generation);
        }
        let key = std::str::from_utf8(parts.next().ok_or(BAD)?).map_err(|_| BAD)?;
        let (generation, value) = parts
            .next()
            .and_then(|r| r.split_at_checked(8))
            .ok_or(BAD)?;
        let expected = u64::from_le_bytes(generation.try_into().map_err(|_| BAD)?);
        let base = self.key.strip_suffix("branch-live-v1-access").ok_or(BAD)?;
        let relative = key.strip_prefix(base).ok_or(BAD)?;
        // ALLOC: one validated source prefix and grant discriminator.
        let grant = key
            .strip_prefix(self.key.as_ref())
            .and_then(|r| r.strip_prefix("-grant-"))
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if !grant && !policy(relative) {
            return Err(BAD);
        }
        let source;
        // Policy keys go through the live store, which journals what its
        // layout journals; grants live beside the access register.
        let store: &dyn BlobStore = if !grant {
            source = LiveStore::open(self.store.clone(), base)?;
            &source
        } else {
            self.store.as_ref()
        };
        // Resolve a lost acknowledgement without repeating a completed
        // mutation. If another CAS wins during recovery, recheck on retry.
        // ALLOC: one bounded confirmation read under the redo reservation.
        let mut check = vec![0; REDO];
        let current = store
            .read_register(key, &mut check)?
            .map_or(0, |r| r.generation);
        if current < expected {
            return Err(BAD);
        }
        if current == expected
            && matches!(
                store.swap_register(key, expected, value)?,
                SwapOutcome::Conflict(_)
            )
        {
            return Err(BlobError::Conflict);
        }
        Ok(read.generation)
    }
}

#[cfg(all(test, feature = "emulator"))]
#[path = "policy_tests.rs"]
mod policy_tests;
#[cfg(all(test, feature = "emulator"))]
#[path = "recovery_tests.rs"]
mod tests;
