//! Publish page addresses before registering, then recheck admission after the page CAS.
use super::*;

impl Page {
    pub(super) fn directory(&self) -> BlobResult<(&str, u64)> {
        let mut rows = self.data.lines().filter_map(|l| l.strip_prefix('@'));
        let Some(row) = rows.next() else {
            return Ok(("", 0));
        };
        let (epoch, n) = row.split_once(':').ok_or(BAD)?;
        if !valid_token(epoch) || rows.next().is_some() {
            return Err(BAD);
        }
        Ok((epoch, n.parse().map_err(|_| BAD)?))
    }
    pub(super) fn empty(&self) -> BlobResult<bool> {
        Ok(self.idle() && self.directory()?.1 == 0)
    }
    pub(super) fn count(&self) -> usize {
        self.data.lines().filter(|l| l.starts_with('+')).count()
    }
}

impl Access {
    pub(super) fn page_key(&self, epoch: &str, n: u64) -> String {
        // ALLOC: marker, random directory incarnation and decimal ordinal.
        format!("{}-gate-{epoch}-{n}", self.key)
    }
    pub(super) fn location(&self, id: &str) -> BlobResult<String> {
        let Some((_, suffix)) = id.split_once(':') else {
            // ALLOC: one bounded root key.
            return Ok(self.key.to_string());
        };
        let (epoch, n) = suffix.split_once(':').ok_or(BAD)?;
        Ok(self.page_key(epoch, n.parse().map_err(|_| BAD)?))
    }
    pub(super) fn registered(&self, page: &Page, id: &str) -> BlobResult<bool> {
        if let Some((_, suffix)) = id.split_once(':') {
            let (epoch, n) = suffix.split_once(':').ok_or(BAD)?;
            let (current, max) = page.directory()?;
            return Ok(epoch == current
                && n.parse::<u64>().map_err(|_| BAD)? <= max
                && self.load_at(&self.location(id)?)?.contains(id));
        }
        Ok(page.contains(id))
    }
    pub(super) fn registrations(&self, page: &Page) -> BlobResult<usize> {
        let (epoch, max) = page.directory()?;
        let mut total = page.count();
        for n in 1..=max {
            total = total
                .checked_add(self.load_at(&self.page_key(epoch, n))?.count())
                .ok_or(BAD)?;
        }
        Ok(total)
    }

    pub(super) fn paged_join(
        &self,
        ticket: &mut Ticket,
        id: &str,
        verify: impl Fn(&Page) -> BlobResult<()>,
    ) -> BlobResult<()> {
        for _ in 0..12 {
            let root = self.load()?;
            if !root.open() {
                return Err(BlobError::Unavailable);
            }
            verify(&root)?;
            let (epoch, max) = root.directory()?;
            for n in (1..=max).rev() {
                // ALLOC: one nonce, optional process tag and directory coordinates.
                let tag = format!("{id}:{epoch}:{n}");
                let result = self.update_at(&self.page_key(epoch, n), |p| {
                    if p.data.len().saturating_add(tag.len()).saturating_add(1) > LIMIT {
                        return Err(BlobError::NotFound);
                    }
                    if p.contains(&tag) {
                        return Err(BlobError::Conflict);
                    }
                    ticket.id.clone_from(&tag);
                    p.data.push_str(&tag);
                    p.data.push('\n');
                    Ok(())
                });
                if matches!(result, Err(BlobError::NotFound)) {
                    continue;
                }
                result?;
                // If draining already passed our page, authorization starts
                // from scratch against the new policy after reopening.
                let fresh = self.load()?;
                if !fresh.open() || fresh.directory()?.0 != epoch {
                    return Err(BlobError::Unavailable);
                }
                return verify(&fresh);
            }
            let fresh = token()?;
            self.update(|p| {
                if !p.open() {
                    return Err(BlobError::Unavailable);
                }
                if p.directory()? != (epoch, max) {
                    return Ok(());
                }
                let prefix = if max == 0 {
                    &fresh
                } else {
                    // ALLOC: one fixed-size directory line.
                    p.remove(&format!("@{epoch}:{max}"));
                    epoch
                };
                // ALLOC: directory line with a checked ordinal.
                p.data
                    .push_str(&format!("@{prefix}:{}\n", max.checked_add(1).ok_or(BAD)?));
                Ok(())
            })?;
        }
        Err(BlobError::Conflict)
    }

    pub(super) fn drained(&self, page: &Page) -> BlobResult<bool> {
        if !page.idle() {
            return Ok(false);
        }
        let (epoch, max) = page.directory()?;
        for n in 1..=max {
            if !self.load_at(&self.page_key(epoch, n))?.idle() {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub(super) fn help_drain(&self) -> BlobResult<bool> {
        let p = self.load()?;
        if p.data.lines().next() != Some(DRAIN) {
            return Ok(true);
        }
        if !self.drained(&p)? {
            return Ok(false);
        }
        self.update(|current| {
            if current.generation != p.generation {
                return Err(BlobError::Conflict);
            }
            current.data.replace_range(..DRAIN.len(), OPEN);
            Ok(())
        })?;
        Ok(true)
    }
}
