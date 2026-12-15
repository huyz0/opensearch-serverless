//! Release a registration only after its last local user finishes.
use super::*;
use std::sync::atomic::Ordering as Order;

/// An operation or an exclusive change. Drop releases only after the caller stops.
pub struct Ticket {
    access: Access,
    pub(super) id: String,
}
impl Ticket {
    /// Recheck supervised source ownership before entering the policy handler.
    /// Other tickets have their own output checks.
    pub fn policy_current(&self) -> bool {
        !self.id.starts_with("!p")
            || self
                .access
                .load()
                .is_ok_and(|p| p.data.lines().next() == Some(&self.id))
    }

    pub(super) fn release(&mut self) -> BlobResult<()> {
        if self.id.is_empty() {
            return Ok(());
        }
        if self.id.starts_with("!p") {
            self.access.finish_owner(&self.id)?;
            self.id.clear();
            return Ok(());
        }
        if self.id.starts_with('!') && self.id.contains('.') {
            self.access.settle(&self.id)?;
        }
        let key = self.access.location(&self.id)?;
        let external = key != self.access.key.as_ref();
        let mut help = external || self.id.starts_with('!');
        let result = self.access.update_at(&key, |page| {
            if self.id.starts_with('!') {
                if page.data.lines().next() != Some(&self.id) {
                    return Err(BlobError::NotFound);
                }
                let next = if page.empty()? { OPEN } else { DRAIN };
                page.data.replace_range(..self.id.len(), next);
                help = next == DRAIN && page.idle();
            } else {
                if !page.contains(&self.id) {
                    return Err(BlobError::NotFound);
                }
                page.remove(&self.id);
                help = page.idle() && (external || page.data.lines().next() == Some(DRAIN));
                if !external && help && page.empty()? {
                    help = false;
                    page.data.replace_range(..DRAIN.len(), OPEN);
                }
            }
            Ok(())
        });
        if !matches!(result, Err(BlobError::NotFound)) {
            result?
        } else {
            help = true
        }
        if help {
            self.access.help_drain()?;
        }
        self.id.clear();
        Ok(())
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        if self.id.starts_with("!p")
            && let Some(proc) = &self.access.process
        {
            proc.finished(&self.id);
        }
        for _ in 0..3 {
            match self.release() {
                Ok(()) | Err(BlobError::NotFound) => {
                    self.access.slots.fetch_sub(1, Order::Release);
                    return;
                }
                Err(_) => std::thread::yield_now(),
            }
        }
        self.access.retry(std::mem::take(&mut self.id));
    }
}

impl Access {
    // Count every in-flight owner and queued release against the same limit.
    pub(super) fn reserve(&self) -> BlobResult<Ticket> {
        self.slots
            .fetch_update(Order::AcqRel, Order::Acquire, |n| {
                (n < 256).then_some(n.saturating_add(1))
            })
            .map_err(|_| BlobError::Unavailable)?;
        Ok(Ticket {
            access: self.clone(),
            // ALLOC: empty until armed with one bounded registration ID.
            id: String::new(),
        })
    }
    fn retry(&self, id: String) {
        let Ok(mut queue) = self.retries.lock() else {
            return;
        };
        // ALLOC: each ID has a reserved slot, at most 256.
        queue.push_back(id);
        if queue.len() != 1 {
            return;
        }
        let access = self.clone();
        if std::thread::Builder::new()
            .name("branch-release".into())
            .spawn(move || access.reconcile())
            .is_err()
        {
            drop(queue);
            self.reconcile();
        }
    }

    fn reconcile(&self) {
        let mut delay = Duration::from_millis(50);
        loop {
            std::thread::sleep(delay);
            let id = {
                let Ok(queue) = self.retries.lock() else {
                    return;
                };
                let Some(id) = queue.front() else { return };
                // ALLOC: one bounded token per active retry worker.
                id.clone()
            };
            let mut pending = Ticket {
                access: self.clone(),
                id,
            };
            while !matches!(pending.release(), Ok(()) | Err(BlobError::NotFound)) {
                delay = delay.saturating_mul(2).min(Duration::from_secs(5));
                std::thread::sleep(delay);
            }
            pending.id.clear();
            let Ok(mut queue) = self.retries.lock() else {
                return;
            };
            queue.pop_front();
            if queue.is_empty() {
                return;
            }
            delay = Duration::from_millis(50);
        }
    }
}
