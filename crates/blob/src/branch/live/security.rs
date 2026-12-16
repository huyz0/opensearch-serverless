//! Journaling the security configuration so a fork carries it (ADR 0216).
//!
//! A source provisioned by this build journals `security/` keys like index
//! metadata, so a fork's cut captures the security configuration together
//! with the data, and a child changes its own copy without touching the
//! source. A source provisioned earlier keeps `security/` in the backing
//! store until [`LiveStore::journal_security`] copies it into the journal
//! once and records that in the control register.
use super::*;
use crate::SliceSource;

/// The control register line that marks `security/` as journaled.
pub(super) const LINE: &str = "~:security";

/// The largest security object copied: a document set marker or one
/// document's content blob is far smaller.
const MAX_OBJECT: u64 = 16 << 20;

/// Keys listed per page while copying.
const PAGE: usize = 1000;

/// What a copied register holds in the backing store afterwards: no
/// security document parses it, so a node that still reads or writes the
/// backing copy fails loudly instead of losing a change, and a rerun knows
/// the key moved.
pub const MOVED: &[u8] = b"\0oss: moved into the branch journal (ADR 0216)";

/// How often one register is recopied when a writer keeps changing it.
const MAX_ATTEMPTS: usize = 16;

/// Listing passes before giving up on a source whose writers keep creating
/// registers.
const MAX_PASSES: usize = 8;

impl LiveStore {
    /// Whether `security/` keys are journaled, so forks carry them.
    #[must_use]
    pub fn security_journaled(&self) -> bool {
        self.security.load(Ordering::Acquire)
    }

    /// Copy a source's `security/` keys from the backing store into the
    /// journal once, then mark the control register so every later open
    /// journals them. Returns how many objects were copied.
    ///
    /// Refused while any branch holds a pin, checked again in the control
    /// write that marks the source: a branch forked before this has no
    /// security in its cut, and must be retired first. Each register (names
    /// starting `_`) is copied at its current generation and then swapped to
    /// [`MOVED`] in the backing store; a writer that changed it in between
    /// makes the swap fail and the key is copied again, and a node that kept
    /// the old layout fails its next write instead of losing it. The copy
    /// runs in passes, each a fresh LIST, until a pass fences no register: a
    /// content blob (`blob-`) a writer created before its register was
    /// fenced is then in the listing. Any other name is refused. A rerun
    /// after an interruption skips moved keys.
    ///
    /// On a source already marked, a run sweeps once: it copies a register
    /// that a node not yet restarted created in the backing store, when the
    /// journal has none, and fences it. Run it again after restarting the
    /// source's nodes.
    ///
    /// # Errors
    /// A pinned branch, an unknown key shape, an object over the copy bound,
    /// a register or listing that kept changing, a concurrent control
    /// change, or a storage failure.
    pub fn journal_security(&self) -> BlobResult<usize> {
        let swept = self.security_journaled();
        let refuse_pins = |control: &Control| {
            if control.pins.values().any(|(cut, _)| cut.is_some()) {
                return Err(BlobError::InvalidArgument(
                    "retire every branch before journaling security: their cuts have none",
                ));
            }
            Ok(())
        };
        if !swept {
            refuse_pins(&self.catalog.control()?)?;
        }
        // ALLOC: two scratch register buffers for the whole copy, MAX_OBJECT each.
        let mut bufs = Buffers {
            value: vec![0; usize::try_from(MAX_OBJECT).map_err(|_| BAD)?],
            scratch: vec![0; usize::try_from(MAX_OBJECT).map_err(|_| BAD)?],
        };
        let mut copied = 0usize;
        for _ in 0..MAX_PASSES {
            let (objects, fenced) = self.pass(&mut bufs, swept)?;
            copied = copied.saturating_add(objects);
            if fenced == 0 || swept {
                if !swept {
                    let mut control = self.catalog.control()?;
                    refuse_pins(&control)?;
                    control.security = true;
                    control.save(&self.catalog)?;
                    self.security.store(true, Ordering::Release);
                }
                return Ok(copied);
            }
        }
        Err(BlobError::Conflict)
    }

    /// One LIST of the source's `security/` keys, copying each: how many
    /// objects it copied and how many registers it fenced.
    fn pass(&self, bufs: &mut Buffers, swept: bool) -> BlobResult<(usize, usize)> {
        // ALLOC: one bounded prefix.
        let prefix = [self.base(), "security/"].concat();
        let backing = &*self.catalog.backing;
        let mut journal = self.clone();
        journal.security = Arc::new(AtomicBool::new(true));
        let (mut copied, mut fenced) = (0usize, 0usize);
        let mut after: Option<String> = None;
        loop {
            // ALLOC: one listed page of at most PAGE key names.
            let mut keys = Vec::new();
            // LIST: a few pages once per source, at the upgrade that journals security.
            let page = backing.list_prefix(&prefix, after.as_deref(), PAGE, &mut |key, _| {
                // ALLOC: one key name, at most PAGE a page.
                keys.push(key.to_owned());
            })?;
            for key in &keys {
                let name = key.rsplit('/').next().ok_or(BAD)?;
                if name.starts_with('_') {
                    if journal.copy_register(key, bufs, swept)? {
                        copied = copied.saturating_add(1);
                        fenced = fenced.saturating_add(1);
                    }
                } else if name.starts_with("blob-") {
                    if journal.copy_blob(key, &mut bufs.value)? {
                        copied = copied.saturating_add(1);
                    }
                } else {
                    return Err(BAD);
                }
            }
            if !page.truncated {
                return Ok((copied, fenced));
            }
            after = keys.pop();
            if after.is_none() {
                return Err(BAD);
            }
        }
    }

    /// Copies one register into this journaling view and fences its backing
    /// copy; false when it was already fenced or is gone. With `swept`, a
    /// register the journal already holds is only fenced: the journal is the
    /// source's copy by then.
    fn copy_register(&self, key: &str, bufs: &mut Buffers, swept: bool) -> BlobResult<bool> {
        let backing = &*self.catalog.backing;
        for _ in 0..MAX_ATTEMPTS {
            let Some(read) = backing.read_register(key, &mut bufs.value)? else {
                return Ok(false);
            };
            let current = bufs.value.get(..read.len).ok_or(BAD)?;
            if current == MOVED {
                return Ok(false);
            }
            let held = self.read_register(key, &mut bufs.scratch)?;
            match held {
                Some(_) if swept => {}
                _ => {
                    let at = held.map_or(0, |r| r.generation);
                    if !matches!(
                        self.swap_register(key, at, current)?,
                        SwapOutcome::Applied(_)
                    ) {
                        return Err(BlobError::Conflict);
                    }
                }
            }
            if matches!(
                backing.swap_register(key, read.generation, MOVED)?,
                SwapOutcome::Applied(_)
            ) {
                return Ok(true);
            }
        }
        Err(BlobError::Conflict)
    }

    /// Copies one immutable content blob into this journaling view unless
    /// it is there already; true when it copied.
    fn copy_blob(&self, key: &str, value: &mut [u8]) -> BlobResult<bool> {
        if self.head(key)?.is_some() {
            return Ok(false);
        }
        let mut filled = 0usize;
        self.catalog.backing.get(
            key,
            ByteRange::Full,
            &mut [0; 8192],
            &mut |chunk: &[u8]| {
                let end = filled.saturating_add(chunk.len());
                value
                    .get_mut(filled..end)
                    .ok_or(BAD)?
                    .copy_from_slice(chunk);
                filled = end;
                Ok(())
            },
        )?;
        self.create_if_absent(key, &mut SliceSource::new(&value[..filled]), &mut [0; 8192])?;
        Ok(true)
    }
}

/// The copy's two register-sized buffers, allocated once.
struct Buffers {
    value: Vec<u8>,
    scratch: Vec<u8>,
}
