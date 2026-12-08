//! Group commit: one leader writes and fsyncs each group of staged
//! records outside the lock; every answer waits until the group covering
//! everything staged before its decision is synced. Also room to stage,
//! rolling to a new segment, and compaction between groups.

use std::sync::PoisonError;

use super::{Guard, QuorumReplica};
use crate::error::Refusal;

impl QuorumReplica {
    /// Makes room to stage `need` bytes: `true` if staged may go ahead
    /// now, `false` if the caller must decide again (the lock was let go).
    pub(super) fn room<'a>(
        &'a self,
        mut g: Guard<'a>,
        need: usize,
    ) -> Result<(Guard<'a>, bool), Refusal> {
        let full = !g.journal.staged.is_empty()
            && g.journal.staged.len().saturating_add(need) > g.staged_cap;
        let roll = g.journal.needs_roll(need);
        if full || roll {
            if g.synced < g.staged || g.leading {
                let target = g.staged;
                return Ok((self.synced(g, target)?, false));
            }
            if roll {
                // Nothing staged or in flight: roll, then compact one
                // segment and delete dead ones while the journal is idle,
                // so compaction runs under steady load too.
                let inner = &mut *g;
                let rolled = inner
                    .journal
                    .roll(&inner.state)
                    .and_then(|()| crate::compact::one(&mut inner.journal, &mut inner.state))
                    .and_then(|()| inner.journal.delete_dead(&inner.state));
                if rolled.is_err() {
                    g.broken = true;
                    self.cond.notify_all();
                    return Err(Refusal::Broken);
                }
            }
        }
        if g.journal.staged.try_reserve(need).is_err() {
            let target = g.staged;
            drop(self.synced(g, target)?);
            return Err(Refusal::Full);
        }
        Ok((g, true))
    }

    pub(super) fn staged(&self, g: &mut Guard<'_>) {
        g.staged = g.staged.saturating_add(1);
        #[cfg(test)]
        {
            g.peak_staged = g.peak_staged.max(g.journal.staged.len());
        }
    }

    /// Answers once everything staged so far is synced.
    pub(super) fn answer<T>(&self, g: Guard<'_>, answer: Result<T, Refusal>) -> Result<T, Refusal> {
        let target = g.staged;
        let _g = self.synced(g, target)?;
        answer
    }

    /// Waits until group `target` is synced, leading the write if nobody is.
    pub(super) fn synced<'a>(&'a self, g: Guard<'a>, target: u64) -> Result<Guard<'a>, Refusal> {
        #[cfg(test)]
        let g = {
            let mut g = g;
            g.waiting = g.waiting.saturating_add(1);
            self.cond.notify_all();
            g
        };
        let result = self.synced_inner(g, target);
        #[cfg(test)]
        let result = result.map(|mut g| {
            g.waiting = g.waiting.saturating_sub(1);
            g
        });
        #[cfg(test)]
        if result.is_err() {
            let mut g = self.lock();
            g.waiting = g.waiting.saturating_sub(1);
        }
        result
    }

    fn synced_inner<'a>(&'a self, mut g: Guard<'a>, target: u64) -> Result<Guard<'a>, Refusal> {
        loop {
            if g.synced >= target {
                return Ok(g);
            }
            if g.broken {
                return Err(Refusal::Broken);
            }
            #[cfg(test)]
            if !g.leading && g.waiting < g.hold_until {
                g = self.cond.wait(g).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            if g.leading {
                g = self.cond.wait(g).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let seq = g.staged;
            let Some(group) = g.journal.take() else {
                g.synced = seq;
                continue;
            };
            g.leading = true;
            drop(g);
            let written = group
                .file
                .append(&group.bytes)
                .and_then(|()| group.file.sync());
            if written.is_err() {
                // Cut back what the failed group wrote, so a reopen without
                // a reboot reads no record that was never synced (fsync
                // errors are not reported twice). Best effort: the journal
                // is broken either way.
                let _cut = group.file.truncate(group.at);
            }
            g = self.lock();
            g.leading = false;
            match written {
                Ok(()) => {
                    g.synced = seq;
                    g.groups = g.groups.saturating_add(1);
                    self.maintain(&mut g);
                }
                Err(_) => g.broken = true,
            }
            self.cond.notify_all();
        }
    }

    /// After a group: compacts one mostly-dead segment and deletes dead
    /// ones, only with nothing staged, so no deleted segment holds a
    /// record whose new copy is not yet synced.
    fn maintain(&self, g: &mut Guard<'_>) {
        if !g.journal.staged.is_empty() {
            return;
        }
        let inner = &mut **g;
        if let Err(_e) = crate::compact::one(&mut inner.journal, &mut inner.state) {
            inner.broken = true;
            return;
        }
        if inner.journal.delete_dead(&inner.state).is_err() {
            inner.broken = true;
        }
    }
}
