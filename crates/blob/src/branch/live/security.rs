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

impl LiveStore {
    /// Whether `security/` keys are journaled, so forks carry them.
    #[must_use]
    pub fn security_journaled(&self) -> bool {
        self.security.load(Ordering::Acquire)
    }

    /// Copy a source's `security/` keys from the backing store into the
    /// journal once, then mark the control register so every later open
    /// journals them. Run it with every source node stopped: a node still
    /// running the old layout would keep writing the backing store. Returns
    /// how many objects were copied; a source already journaled copies none.
    ///
    /// Registers (names starting `_`) are created in the journal with their
    /// current value; content blobs (`blob-`) by conditional creation, so a
    /// repeated or concurrent run converges. Any other name is refused.
    ///
    /// # Errors
    /// An unknown key shape, an object over the copy bound, a concurrent
    /// control change, or a storage failure.
    pub fn journal_security(&self) -> BlobResult<usize> {
        if self.security_journaled() {
            return Ok(0);
        }
        // ALLOC: one bounded prefix.
        let prefix = [self.base(), "security/"].concat();
        let backing = &*self.catalog.backing;
        let mut copied = 0usize;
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
                self.copy_one(key)?;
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

    fn copy_one(&self, key: &str) -> BlobResult<()> {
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
            let Some(read) = backing.read_register(key, &mut value)? else {
                return Ok(());
            };
            // A run interrupted after this key already created it.
            journal.create_register(key, &value[..read.len])?;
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
