//! Shedding an idle held shard past the high disk mark
//! (docs/specs/ebs-disk-shed): in hybrid mode the object store keeps every
//! published commit, so a holder short of disk gives up the pins of a shard
//! no writer has asked about for longer than a counted confirmation lives,
//! without copying it anywhere. Its next publish asks holders afresh.

use std::cmp::Reverse;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[cfg(test)]
use super::super::Owned;
use super::super::named::{Named, held_name};
use super::super::{LocalCopies, evict};
use super::Pins;
#[cfg(test)]
use oss_cluster::pins::CommitKey;

impl LocalCopies {
    /// A confirmation for `shard` starts: the shard is not shed until it
    /// is answered.
    pub(in crate::local_copy) fn begin_answer(&self, shard: &str) {
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one entry a shard being confirmed, bounded by the lane's workers.
        let n = pins.answering.entry(shard.to_owned()).or_insert(0);
        *n = n.saturating_add(1);
    }

    /// A confirmation for `shard` is answered: its idle time starts now.
    pub(in crate::local_copy) fn end_answer(&self, shard: &str) {
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pins = &mut *pins;
        if let Some(n) = pins.answering.get_mut(shard) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                pins.answering.remove(shard);
            }
        }
        if let Some(held) = pins.by_shard.get_mut(shard) {
            held.touched = Some(Instant::now());
        }
    }

    /// Sheds one held shard idle for at least `idle` at `now` (a shard not
    /// answered since start counts from `since`), with no confirmation
    /// being answered and whose log records no copy of an index kept on
    /// node disks (no bucket copy stands behind those: docs/specs/ebs-accept,
    /// EA-vi design S): the one letting go of the most bytes no other shard
    /// names, then the one storing the most entries, then the one idle
    /// longest. Its pin log is removed before anything is deleted; when
    /// that fails nothing changes. Returns the bytes let go of, or `None`
    /// when nothing was shed.
    pub fn shed_one(&self, idle: Duration, now: Instant, since: Instant) -> Option<u64> {
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pins = &mut *pins;
        let (freed, shard) = pins
            .by_shard
            .iter()
            .filter(|(shard, held)| {
                let touched = held.touched.unwrap_or(since);
                !held.on_disks
                    && !pins.answering.contains_key(*shard)
                    && now.saturating_duration_since(touched) >= idle
            })
            .map(|(shard, held)| {
                let own = named.own_bytes(&held_name(shard));
                let touched = held.touched.unwrap_or(since);
                (Reverse(own), Reverse(held.pins.stored()), touched, shard)
            })
            .min()
            // ALLOC: the shard's name, one a shed.
            .map(|(own, _, _, shard)| (own.0, shard.clone()))?;
        if !self.let_go_locked(&mut named, pins, &shard) {
            self.shared.disk.shed_failed.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        self.shared.disk.shed.fetch_add(1, Ordering::Relaxed);
        self.shared
            .disk
            .shed_bytes
            .fetch_add(freed, Ordering::Relaxed);
        Some(freed)
    }

    /// Lets every pin of `shard` go unless a confirmation of it is being
    /// answered or was answered at or after `looked`, when its index was
    /// looked up and found gone: whether it was let go (or held nothing).
    /// A confirmation answered after the look-up may be of a newer index
    /// under the shard's name (docs/specs/ebs-repair-walk W5,
    /// docs/specs/ebs-node-gc).
    pub fn release_untouched_since(&self, shard: &str, looked: Instant) -> bool {
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pins.answering.contains_key(shard) {
            return false;
        }
        match pins.by_shard.get(shard) {
            None => return true,
            // A writer asked for it after the index was looked up.
            Some(held) if held.touched.is_some_and(|t| t >= looked) => return false,
            Some(_) => {}
        }
        self.let_go_locked(&mut named, &mut pins, shard)
    }

    /// Lets every pin of `shard` go after a copy from named sources that
    /// started at `started` failed for good; called only when the shard
    /// held nothing before the copy. Nothing is let go while another
    /// confirmation of it is being answered (the failed copy's own counts
    /// as one) or when one was answered since: a failed copy leaves no pins
    /// (docs/specs/ebs-accept, EA-iii design D5). Whether it was let go (or
    /// held nothing).
    pub(in crate::local_copy) fn let_go_failed(&self, shard: &str, started: Instant) -> bool {
        let mut named = self
            .shared
            .named
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if pins.answering.get(shard).is_some_and(|n| *n > 1) {
            return false;
        }
        match pins.by_shard.get(shard) {
            None => return true,
            Some(held) if held.touched.is_some_and(|t| t >= started) => return false,
            Some(_) => {}
        }
        self.let_go_locked(&mut named, &mut pins, shard)
    }

    /// Whether `shard` has pins.
    pub(in crate::local_copy) fn has_pins(&self, shard: &str) -> bool {
        self.shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_shard
            .contains_key(shard)
    }

    /// Whether `shard` has pins or a confirmation of it is being answered:
    /// a record line naming it stays (docs/specs/ebs-node-gc).
    pub fn holds(&self, shard: &str) -> bool {
        let pins = self
            .shared
            .pins
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pins.by_shard.contains_key(shard) || pins.answering.contains_key(shard)
    }

    /// Lets `shard`'s pins and the files only they name go, under both
    /// locks: its pin log is removed, and its directory fsynced, before any
    /// delete, so a crash never finds sets on disk without their files.
    /// False, changing nothing, when the log cannot be removed.
    fn let_go_locked(&self, named: &mut Named, pins: &mut Pins, shard: &str) -> bool {
        if self.pin_files.remove(shard).is_err() {
            return false;
        }
        if let Some(gone) = pins.by_shard.remove(shard) {
            pins.stored = pins.stored.saturating_sub(gone.pins.stored());
            pins.bytes = pins.bytes.saturating_sub(gone.bytes);
        }
        let unnamed = named
            .pin(&held_name(shard), &[], usize::MAX)
            .unwrap_or_default();
        let names = evict::let_go(named, &unnamed, &self.extents);
        evict::delete_all(&self.local, &names, &self.shared);
        true
    }

    /// The sheds' counters as a JSON object, once anything was shed or a
    /// shed failed (`serverless_copies.shed` in node stats).
    #[must_use]
    pub fn shed_stats_json(&self) -> Option<String> {
        let disk = &self.shared.disk;
        let (shed, bytes, failed) = (
            disk.shed.load(Ordering::Relaxed),
            disk.shed_bytes.load(Ordering::Relaxed),
            disk.shed_failed.load(Ordering::Relaxed),
        );
        // ALLOC: one short object a stats request.
        (shed > 0 || failed > 0)
            .then(|| format!(r#"{{"shed":{shed},"shed_bytes":{bytes},"failed":{failed}}}"#))
    }
}

#[cfg(test)]
impl Pins {
    /// Every kept set of `shard`, with its extents.
    pub(in crate::local_copy) fn snapshot(&self, shard: &str) -> Vec<(CommitKey, Vec<Owned>)> {
        self.by_shard.get(shard).map_or_else(Vec::new, |h| {
            h.pins
                .each()
                .map(|(k, set)| (k, set.iter().map(|r| (r.0.to_string(), r.1, r.2)).collect()))
                .collect()
        })
    }

    /// Whether `shard` is held.
    pub(in crate::local_copy) fn holds(&self, shard: &str) -> bool {
        self.by_shard.contains_key(shard)
    }
}
