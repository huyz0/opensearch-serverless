//! Grant changes and exclusive source policy updates.
use super::*;
impl Access {
    pub(super) fn spill_key(base: &str, read: &str) -> String {
        use sha2::{Digest, Sha256};
        // ALLOC: fixed length digest of the validated exact grant.
        let mut key = format!("{base}-grant-");
        use std::fmt::Write;
        for byte in Sha256::digest(read.as_bytes()) {
            let _ = write!(key, "{byte:02x}");
        }
        key
    }
    pub(super) fn external(&self, key: &str) -> BlobResult<(u8, u64)> {
        let mut buf = [0; 1];
        let Some(read) = self.store.read_register(key, &mut buf)? else {
            return Ok((0, 0));
        };
        if read.len != 1 || buf[0] > 2 {
            return Err(BAD);
        }
        Ok((buf[0], read.generation))
    }

    /// Block admission and wait for all previously admitted requests to stop.
    /// Keep the returned fence through the source policy update.
    ///
    /// # Errors
    /// A competing update, a pending gateway, or an unavailable register.
    pub fn fence(&self, wait: Duration) -> BlobResult<Ticket> {
        // ALLOC: unique owner prevents a lost unlock response from reopening a later fence.
        let mut ticket = self.reserve()?;
        let owner = if let Some(proc) = &self.process {
            // ALLOC: a nonce and the supervised process identity.
            let owner = self.tag(format!("!p{}", token()?));
            proc.claim(&owner)?;
            ticket.id.clone_from(&owner);
            owner
        } else {
            // ALLOC: one fixed-size unsupervised nonce.
            format!("!{}", token()?)
        };
        self.update_admission(|page| {
            if !page.open() {
                return Err(BlobError::Conflict);
            }
            ticket.id.clone_from(&owner);
            page.data.replace_range(..OPEN.len(), &ticket.id);
            Ok(())
        })?;
        let start = Instant::now();
        loop {
            let page = self.load()?;
            if page.data.lines().next() != Some(&owner) {
                return Err(BlobError::Conflict);
            }
            if self.drained(&page)? {
                break;
            }
            drop(page);
            if start.elapsed() >= wait {
                return Err(BlobError::Conflict);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        if let Some(proc) = &self.process {
            proc.arm(&owner)?;
        }
        Ok(ticket)
    }

    /// Replace one exact branch permission. None revokes, false reads, true edits.
    ///
    /// # Errors
    /// Invalid name, undrained operation, concurrent update or storage failure.
    pub fn set(
        &self,
        branch: &str,
        index: &str,
        user: &str,
        permission: Option<bool>,
        wait: Duration,
    ) -> BlobResult<()> {
        let read = grant(branch, index, user, false)?;
        let edit = grant(branch, index, user, true)?;
        // Publish the new grant and invalidate outstanding operations in
        // the same CAS. The last acknowledgement reopens admission even if
        // the administrative client has already disconnected.
        let draining = std::cell::Cell::new(false);
        let mut pending = false;
        self.update_admission(|page| {
            if !page.open() {
                return Err(BlobError::Conflict);
            }
            // Once overflow begins a new grant never moves back into the
            // shared register. A removed inline grant can only return externally.
            let external = !page.contains(&read)
                && !page.contains(&edit)
                && (page.contains("spill")
                    || page.data.len().saturating_add(edit.len()) >= LIMIT / 16);
            pending = external;
            if external {
                let key = Self::spill_key(&self.key, &read);
                let (_, generation) = self.external(&key)?;
                let value = permission.map_or(0, |write| if write { 2 } else { 1 });
                let digest = key.rsplit_once('-').ok_or(BAD)?.1;
                // ALLOC: digest, previous generation and one permission byte.
                let record = format!("~{digest}:{generation}:{value}");
                page.data.replace_range(..OPEN.len(), &record);
                if !page.contains("spill") {
                    page.data.push_str("spill\n");
                }
                return Ok(());
            }
            page.remove(&read);
            page.remove(&edit);
            if let Some(write) = permission {
                page.data.push_str(if write { &edit } else { &read });
                page.data.push('\n');
            }
            if page.data.len().saturating_add(30) > LIMIT {
                return Err(BlobError::Unavailable);
            }
            draining.set(!page.empty()?);
            if draining.get() {
                page.data.replace_range(..OPEN.len(), DRAIN);
            }
            Ok(())
        })?;
        let start = Instant::now();
        if pending {
            draining.set(self.ready_root()?.data.lines().next() == Some(DRAIN));
        }
        while draining.get() && !self.help_drain()? {
            if start.elapsed() >= wait {
                return Err(BlobError::Conflict);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
}

// A grant edit is fully specified before the barrier closes. No need to
// establish whether the original writer is alive. The original and all
// helpers can only apply the same CAS to the same one-byte register.
pub(super) fn grant_record(line: &str) -> BlobResult<(&str, u64, u8)> {
    let mut parts = line.strip_prefix('~').ok_or(BAD)?.split(':');
    let digest = parts.next().ok_or(BAD)?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BAD);
    }
    let generation = parts.next().ok_or(BAD)?.parse().map_err(|_| BAD)?;
    let value = match parts.next() {
        Some("0") => 0,
        Some("1") => 1,
        Some("2") => 2,
        _ => return Err(BAD),
    };
    if parts.next().is_some() {
        return Err(BAD);
    }
    Ok((digest, generation, value))
}

impl Access {
    fn complete_grant(&self, header: &str) -> BlobResult<()> {
        let (digest, generation, value) = grant_record(header)?;
        // ALLOC: validated register suffix with a fixed-size grant digest.
        let key = format!("{}-grant-{digest}", self.key);
        if matches!(
            self.store.swap_register(&key, generation, &[value])?,
            SwapOutcome::Conflict(_)
        ) {
            let (seen, current) = self.external(&key)?;
            if current == generation || seen != value {
                return Err(BlobError::Conflict);
            }
        }
        Ok(())
    }

    // Use only on admission and mutation. Output checks must see closure
    // immediately, without waiting for recovery or helping a remote edit.
    pub(super) fn ready_root(&self) -> BlobResult<Page> {
        for _ in 0..12 {
            let mut page = self.load()?;
            let header = page.data.lines().next().ok_or(BAD)?;
            if header.starts_with("?p") || (header.starts_with("!p") && self.stalled()?) {
                self.takeover(page)?;
                continue;
            }
            let next = if header.starts_with('~') {
                if !page.contains("spill") {
                    return Err(BAD);
                }
                self.complete_grant(header)?;
                if self.drained(&page)? { OPEN } else { DRAIN }
            } else if header == DRAIN && page.idle() && self.drained(&page)? {
                OPEN
            } else {
                return Ok(page);
            };
            page.data.replace_range(..header.len(), next);
            if let SwapOutcome::Applied(generation) =
                self.store
                    .swap_register(&self.key, page.generation, page.data.as_bytes())?
            {
                page.generation = generation;
                return Ok(page);
            }
        }
        Err(BlobError::Conflict)
    }
}
