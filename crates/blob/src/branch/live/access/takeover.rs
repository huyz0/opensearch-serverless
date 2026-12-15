//! An exclusive source fence is revocable only when every policy CAS
//! must first occupy the deployment's conditional redo slot.
use super::*;

// A liveness hint, never evidence that the handler stopped.
const QUIET_MS: u64 = 60_000;

pub(super) fn managed(line: &str) -> bool {
    line.strip_prefix("!p")
        .or_else(|| line.strip_prefix("?p"))
        .and_then(|tail| tail.split_once('.'))
        .is_some_and(|(nonce, child)| valid_token(nonce) && valid_process(child))
}

impl Access {
    /// Interrupt the observed supervised source writer and finish its last
    /// recorded publication. Never remove a gateway or mount registration.
    ///
    /// # Errors
    /// Stale observation, unsupported owner, competing helper or storage fault.
    pub fn recover_policy(&self, observed: u64) -> BlobResult<()> {
        let page = self.load()?;
        if observed == 0 || observed != page.generation {
            return Err(BlobError::Conflict);
        }
        self.takeover(page)
    }

    pub(super) fn stalled(&self) -> BlobResult<bool> {
        if self.store.age_millis(&self.key)?.unwrap_or_default() < QUIET_MS {
            return Ok(false);
        }
        Ok(self
            .store
            .age_millis(&self.redo_key())?
            .is_none_or(|age| age >= QUIET_MS))
    }

    // Normal completion, a confirmed exit, and a peer interruption use
    // the same transition. Never release another request on an old retry.
    pub(super) fn finish_owner(&self, owner: &str) -> BlobResult<()> {
        let page = self.load()?;
        let line = page.data.lines().next().ok_or(BAD)?;
        if !managed(line) || line.get(1..) != owner.get(1..) {
            return Ok(());
        }
        self.takeover(page)
    }

    pub(super) fn takeover(&self, mut page: Page) -> BlobResult<()> {
        let line = page.data.lines().next().ok_or(BAD)?;
        if !managed(line) {
            return Err(BlobError::Denied);
        }
        // ALLOC: two bounded representations of the exact supervised owner.
        let mut owner = line.to_owned();
        owner.replace_range(..1, "!");
        if line.starts_with('!') {
            page.data.replace_range(..1, "?");
            if !matches!(
                self.store
                    .swap_register(&self.key, page.generation, page.data.as_bytes())?,
                SwapOutcome::Applied(_)
            ) {
                return Err(BlobError::Conflict);
            }
        }
        drop(page);
        // Every old proposal must have read its redo generation BEFORE
        // checking the exact !p owner. If a delayed proposal wins this
        // race, re-read and resolve it before attempting to seal again.
        for _ in 0..12 {
            let prior = self.settle(&owner)?;
            let mut current = self.load()?;
            let header = current.data.lines().next().ok_or(BAD)?;
            if !header.starts_with("?p") || header.get(1..) != owner.get(1..) {
                return Ok(());
            }
            if matches!(
                self.store
                    .swap_register(&self.redo_key(), prior, b"sealed")?,
                SwapOutcome::Conflict(_)
            ) {
                continue;
            }
            let next = if self.drained(&current)? { OPEN } else { DRAIN };
            current.data.replace_range(..owner.len(), next);
            if matches!(
                self.store
                    .swap_register(&self.key, current.generation, current.data.as_bytes())?,
                SwapOutcome::Applied(_)
            ) {
                if next == DRAIN {
                    self.help_drain()?;
                }
                return Ok(());
            }
        }
        Err(BlobError::Conflict)
    }
}
