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

impl LiveStore {
    /// Whether `security/` keys are journaled, so forks carry them.
    #[must_use]
    pub fn security_journaled(&self) -> bool {
        self.security.load(Ordering::Acquire)
    }

    /// Copy a source's `security/` keys from the backing store into the
    /// journal once, then mark the control register so every later open
    /// journals them. Returns how many objects were copied; a source already
    /// journaled copies none.
    ///
    /// Refused while any branch holds a pin: a branch forked before this has
    /// no security in its cut, and must be retired first. Each register
    /// (names starting `_`) is copied at its current generation and then
    /// swapped to [`MOVED`] in the backing store; a writer that changed it
    /// in between makes the swap fail and the key is copied again, and a
    /// node that kept the old layout fails its next write instead of losing
    /// it. Restart the source's nodes afterwards. Content blobs (`blob-`) are
    /// immutable and created at most once. Any other name is refused. A rerun
    /// after an interruption skips moved keys.
    ///
    /// # Errors
    /// A pinned branch, an unknown key shape, an object over the copy bound,
    /// a register that kept changing, a concurrent control change, or a
    /// storage failure.
    pub fn journal_security(&self) -> BlobResult<usize> {
        if self.security_journaled() {
            return Ok(0);
        }
        if self
            .catalog
            .control()?
            .pins
            .values()
            .any(|(cut, _)| cut.is_some())
        {
            return Err(BlobError::InvalidArgument(
                "retire every branch before journaling security: their cuts have none",
            ));
        }
        // ALLOC: one bounded prefix.
        let prefix = [self.base(), "security/"].concat();
        let backing = &*self.catalog.backing;
        let mut copied = 0usize;
        // ALLOC: one scratch register buffer for the whole copy, MAX_OBJECT.
        let mut scratch = vec![0; usize::try_from(MAX_OBJECT).map_err(|_| BAD)?];
        let mut after: Option<String> = None;
        loop {
            // ALLOC: one listed page of at most PAGE key names.
            let mut keys = Vec::new();
            // LIST: once per source, at the upgrade that journals security.
            let page = backing.list_prefix(&prefix, after.as_deref(), PAGE, &mut |key, _| {
                // ALLOC: one key name, at most PAGE a page.
                keys.push(key.to_owned());
            })?;
            for key in &keys {
                self.copy_one(key, &mut scratch)?;
                copied = copied.saturating_add(1);
            }
            if !page.truncated {
                break;
            }
            after = keys.pop();
            if after.is_none() {
                return Err(BAD);
            }
        }
        let mut control = self.catalog.control()?;
        control.security = true;
        control.save(&self.catalog)?;
        self.security.store(true, Ordering::Release);
        Ok(copied)
    }

    fn copy_one(&self, key: &str, scratch: &mut [u8]) -> BlobResult<()> {
        let backing = &*self.catalog.backing;
        let name = key.rsplit('/').next().ok_or(BAD)?;
        let len = backing.head(key)?.map_or(0, |m| m.len);
        if len > MAX_OBJECT {
            return Err(BAD);
        }
        // ALLOC: one security object bounded by MAX_OBJECT.
        let mut value = vec![0; usize::try_from(len).map_err(|_| BAD)?];
        let mut journal = self.clone();
        journal.security = Arc::new(AtomicBool::new(true));
        if name.starts_with('_') {
            // ALLOC: one register value, bounded by MAX_OBJECT.
            value.resize(value.len().max(MOVED.len()), 0);
            for _ in 0..MAX_ATTEMPTS {
                let Some(read) = backing.read_register(key, &mut value)? else {
                    return Ok(());
                };
                let current = &value[..read.len];
                if current == MOVED {
                    return Ok(());
                }
                let at = journal
                    .read_register(key, scratch)?
                    .map_or(0, |r| r.generation);
                if !matches!(
                    journal.swap_register(key, at, current)?,
                    SwapOutcome::Applied(_)
                ) {
                    return Err(BlobError::Conflict);
                }
                if matches!(
                    backing.swap_register(key, read.generation, MOVED)?,
                    SwapOutcome::Applied(_)
                ) {
                    return Ok(());
                }
            }
            return Err(BlobError::Conflict);
        } else if name.starts_with("blob-") {
            let mut filled = 0usize;
            backing.get(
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
            journal.create_if_absent(
                key,
                &mut SliceSource::new(&value[..filled]),
                &mut [0; 8192],
            )?;
        } else {
            return Err(BAD);
        }
        Ok(())
    }
}
