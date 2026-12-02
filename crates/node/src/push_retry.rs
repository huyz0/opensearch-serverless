//! Pushes a reader did not answer: kept, bounded, and sent again once the
//! reader answers a probe, sent with a growing wait.
//!
//! A reader that has a shard open learns of a new commit only from a push, so
//! a push lost to it leaves it on the commit it holds until the writer
//! publishes again, which for a shard that goes quiet is never. Sending a
//! push again is harmless: a reader keeps a pushed commit only when it is
//! newer than the one it holds.
//!
//! The wait is a reader's, not a push's: while a reader has left a push
//! unanswered, the writer sends it nothing but one probe at a time, and keeps
//! the newest commit of each shard for it. The waits grow to [`MAX_WAIT`]. A
//! reader that answers no probe in [`ATTEMPTS`] and has left the membership is
//! given up: its pushes are dropped, and it is no longer counted as having any
//! shard open. One that still holds its lease is probed on, at the longest
//! wait, so a reader back from a pause or a partition hears of the commits it
//! missed. A reader that died costs one probe a wait until its lease lapses,
//! not one send a commit.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_transport::actions::push::PushRequest;

/// How many pushes wait to be sent again; past it a failed push is dropped.
pub const MAX_OWED: usize = 4096;

/// How many probes a reader gets before it may be given up.
pub const ATTEMPTS: u32 = 4;

/// The wait before a reader's first probe; each one after waits four times
/// longer: 100 ms, 400 ms, 1.6 s, 6.4 s, 25.6 s, then [`MAX_WAIT`].
pub const FIRST_WAIT: Duration = Duration::from_millis(100);

/// The longest wait between two probes of a reader.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// A push owed to one reader: the index, the shard and the reader.
pub(crate) type OwedKey = (String, u32, String);

/// A reader that left a push unanswered.
struct Silent {
    /// Probes already sent.
    attempts: u32,
    due: Instant,
}

/// The pushes owed to readers, at most one a reader of a shard: the newest.
#[derive(Default)]
pub(crate) struct Owing {
    owed: BTreeMap<OwedKey, Arc<PushRequest>>,
    silent: BTreeMap<String, Silent>,
    dropped: u64,
}

/// The wait after `attempts` probes.
fn wait(attempts: u32) -> Duration {
    FIRST_WAIT
        .saturating_mul(4_u32.saturating_pow(attempts))
        .min(MAX_WAIT)
}

impl Owing {
    /// Whether `reader` left a push unanswered and has not answered since:
    /// a push to it is kept, not sent.
    pub(crate) fn is_silent(&self, reader: &str) -> bool {
        self.silent.contains_key(reader)
    }

    /// Keeps `request` for `key`, replacing an older one; the reader is
    /// probed after the first wait unless it already waits. Dropped when
    /// [`MAX_OWED`] pushes already wait.
    pub(crate) fn owe(&mut self, key: OwedKey, request: &Arc<PushRequest>, now: Instant) {
        if self.owed.len() >= MAX_OWED && !self.owed.contains_key(&key) {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        if !self.silent.contains_key(&key.2) {
            let silent = Silent {
                attempts: 0,
                due: now.checked_add(wait(0)).unwrap_or(now),
            };
            // ALLOC: one entry a reader with a push owed, at most MAX_OWED.
            self.silent.insert(key.2.clone(), silent);
        }
        // ALLOC: one entry a push a reader did not answer, at most MAX_OWED.
        self.owed.insert(key, Arc::clone(request));
    }

    /// Forgets what `key` was owed: the reader answered a newer push.
    pub(crate) fn settle(&mut self, key: &OwedKey) {
        self.owed.remove(key);
    }

    /// When the next probe is due, if a reader waits.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.silent.values().map(|s| s.due).min()
    }

    /// One push for each of at most `max` readers due a probe at `now`,
    /// taken out of what they are owed.
    pub(crate) fn probes(&mut self, now: Instant, max: usize) -> Vec<(OwedKey, Arc<PushRequest>)> {
        // ALLOC: the names of the readers due, at most `max`.
        let due: Vec<String> = self
            .silent
            .iter()
            .filter(|(_, s)| s.due <= now)
            .map(|(r, _)| r.clone())
            .take(max)
            .collect();
        let mut probes = Vec::new();
        for reader in due {
            match self.owed_to(&reader).into_iter().next() {
                Some(key) => {
                    if let Some(request) = self.owed.remove(&key) {
                        // ALLOC: one probe a reader due, at most `max`.
                        probes.push((key, request));
                    }
                }
                // Every push owed to it was settled or replaced: it answered.
                None => {
                    self.silent.remove(&reader);
                }
            }
        }
        probes
    }

    /// The keys owed to `reader`.
    fn owed_to(&self, reader: &str) -> Vec<OwedKey> {
        // ALLOC: the keys of one reader's owed pushes, at most MAX_OWED.
        self.owed
            .keys()
            .filter(|k| k.2 == reader)
            .cloned()
            .collect()
    }

    /// `reader` answered its probe: it is no longer silent, and the rest of
    /// what it is owed is taken, to be sent now.
    pub(crate) fn answered(&mut self, reader: &str) -> Vec<(OwedKey, Arc<PushRequest>)> {
        self.silent.remove(reader);
        self.owed_to(reader)
            .into_iter()
            .filter_map(|key| self.owed.remove(&key).map(|request| (key, request)))
            .collect()
    }

    /// `probe` went unanswered: its reader waits longer, or, after
    /// [`ATTEMPTS`] probes and once it is no longer a `member`, is given up
    /// and every push owed to it dropped. The shards it was given up on, when
    /// it was.
    pub(crate) fn unanswered(
        &mut self,
        probe: (OwedKey, Arc<PushRequest>),
        now: Instant,
        member: bool,
    ) -> Option<Vec<(String, u32)>> {
        let (key, request) = probe;
        let reader = key.2.clone();
        // A newer push owed to it while the probe was out is kept instead.
        self.owed.entry(key).or_insert(request);
        let silent = self.silent.get_mut(&reader)?;
        silent.attempts = silent.attempts.saturating_add(1);
        if silent.attempts < ATTEMPTS || member {
            silent.due = now.checked_add(wait(silent.attempts)).unwrap_or(now);
            return None;
        }
        self.silent.remove(&reader);
        let keys = self.owed_to(&reader);
        self.dropped = self
            .dropped
            .saturating_add(u64::try_from(keys.len()).unwrap_or(u64::MAX));
        Some(
            keys.into_iter()
                .filter_map(|key| self.owed.remove(&key).map(|_| (key.0, key.1)))
                .collect(),
        )
    }

    /// How many pushes wait.
    pub(crate) fn len(&self) -> usize {
        self.owed.len()
    }

    /// How many pushes were dropped unanswered.
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests;
