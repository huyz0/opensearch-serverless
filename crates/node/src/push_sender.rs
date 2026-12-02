//! What a writer does after it publishes a commit: tell the readers of the
//! shard (`internal:serverless/commit/push`).
//!
//! Ported from the send side of the shell's `CommitPush`
//! (`serverless/shell/src/main/java/org/opensearch/serverless/transport/CommitPush.java`:
//! `published`, `readersOpen`). The commit register value goes to the readers
//! placement ranks first for the shard, other than this node, and to the
//! readers that answered the last push that they have the shard open, in
//! parallel. A reader that answers that it has the shard open is remembered,
//! so it keeps hearing of the shard's commits after placement ranks it lower.
//! A push a reader does not answer is sent again (`push_retry`): an open
//! reader learns of a commit only from a push.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_transport::actions::push::PushRequest;
use oss_transport::stream::TaskId;

use crate::push_retry::{OwedKey, Owing};

/// How many shards' open readers are remembered.
pub const MAX_SHARDS: usize = 4096;

/// The most sends in flight at once, each on its own thread.
pub const MAX_PARALLEL: usize = 16;

/// The most pushes a probe round sends to the readers that answered it;
/// the rest stay owed, for the next round.
pub const MAX_CATCH_UP: usize = 4 * MAX_PARALLEL;

/// The most silent readers probed in one round, one wave of sends; the rest
/// stay due.
pub const MAX_PROBES: usize = MAX_PARALLEL;

/// A push that did not reach its reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkError;

/// The readers a shard's pushes go to.
pub trait PushTargets: Sync {
    /// The readers of shard `shard` of `index`, best first, other than this
    /// node.
    fn readers(&self, index: &str, shard: u32) -> Vec<String>;

    /// The readers of [`PushTargets::readers`] that are not of this build:
    /// the ones that cannot take the writer's tail overlay and need each
    /// commit instead. None unless the targets can tell the builds apart.
    fn other_build_readers(&self, _index: &str, _shard: u32) -> Vec<String> {
        Vec::new()
    }

    /// Whether `reader` still holds a lease and has not announced a leave:
    /// a silent reader is probed until it answers or this says no. The
    /// default, for targets that cannot tell, says no, so a silent reader is
    /// given up after its first probes; the node's targets read the leases.
    fn is_member(&self, _reader: &str) -> bool {
        false
    }
}

/// Where a writer keeps the readers that told it they have a shard open.
pub trait HoldsReaders: Send + Sync {
    /// Counts `reader` as having shard `shard` of `index` open, so the
    /// shard's next commits are pushed to it.
    fn holds(&self, index: &str, shard: u32, reader: &str);
}

impl<T: PushTargets + Send, L: PushLink + Send> HoldsReaders for PushSender<T, L> {
    fn holds(&self, index: &str, shard: u32, reader: &str) {
        self.note(index, shard, reader, true);
    }
}

/// How a push reaches one reader.
pub trait PushLink: Sync {
    /// Sends `request` to `target` and gives whether it has the shard open.
    ///
    /// # Errors
    ///
    /// [`LinkError`] when the push was not answered.
    fn send(&self, target: &str, request: &PushRequest) -> Result<bool, LinkError>;
}

/// What a publish tells the readers.
#[derive(Clone, Copy, Debug)]
pub struct Published<'a> {
    /// The index's name.
    pub index: &'a str,
    /// The index's uuid.
    pub uuid: &'a str,
    /// The shard.
    pub shard: u32,
    /// The commit register's value, as the publish wrote it.
    pub commit: &'a [u8],
    /// The descriptor's mapping version, or -1.
    pub mapping_version: i64,
    /// The descriptor's settings version, or -1.
    pub settings_version: i64,
    /// Whether only the readers of another build hear of it.
    pub other_builds_only: bool,
}

/// A shard's open readers, with the tick it was last pushed at.
type Remembered = (u64, BTreeSet<String>);

/// Sends published commits to readers.
pub struct PushSender<T, L> {
    targets: T,
    link: L,
    enabled: bool,
    /// Each shard's open readers, with when they were last pushed to.
    open: Mutex<BTreeMap<(String, u32), Remembered>>,
    used: AtomicU64,
    owing: Mutex<Owing>,
    sent: AtomicU64,
    failed: AtomicU64,
    resent: AtomicU64,
    evicted: AtomicU64,
}

impl<T: PushTargets, L: PushLink> PushSender<T, L> {
    /// A sender over `targets` and `link`; `enabled` false sends nothing.
    pub fn new(targets: T, link: L, enabled: bool) -> Self {
        Self {
            targets,
            link,
            enabled,
            // ALLOC: empty; at most MAX_SHARDS shards, a few readers each.
            open: Mutex::new(BTreeMap::new()),
            used: AtomicU64::new(0),
            owing: Mutex::new(Owing::default()),
            sent: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            resent: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    /// Sends the commit of a publish to the shard's readers: the ones
    /// placement ranks first, and, unless only other builds hear of it, the
    /// ones that last answered that they have it open.
    pub fn published(&self, published: Published<'_>) {
        self.published_at(published, None);
    }

    /// As [`PushSender::published`], with what is owed timed from `now`, or
    /// from when the sends end.
    fn published_at(&self, published: Published<'_>, now: Option<Instant>) {
        if !self.enabled {
            return;
        }
        let mut targets = if published.other_builds_only {
            self.targets
                .other_build_readers(published.index, published.shard)
        } else {
            self.targets.readers(published.index, published.shard)
        };
        if !published.other_builds_only {
            for reader in self.open_readers(published.index, published.shard) {
                if !targets.contains(&reader) {
                    // ALLOC: one name a reader that has the shard open.
                    targets.push(reader);
                }
            }
        }
        if targets.is_empty() {
            return;
        }
        let request = Arc::new(PushRequest {
            parent: TaskId::EMPTY,
            // ALLOC: one name and one uuid a publish.
            index_name: published.index.to_owned(),
            index_uuid: published.uuid.to_owned(),
            shard: i32::try_from(published.shard).unwrap_or(i32::MAX),
            // ALLOC: one commit a publish, a register value.
            commit: published.commit.to_vec(),
            blocks: Vec::new(),
            mapping_version: published.mapping_version,
            settings_version: published.settings_version,
        });
        let key = |target: &String| -> OwedKey {
            // ALLOC: one key a reader of the publish.
            (published.index.to_owned(), published.shard, target.clone())
        };
        // A reader that left a push unanswered is kept this one, to be sent
        // when it answers its probe.
        let sends: Vec<String> = {
            let mut owing = self.owing.lock().unwrap_or_else(PoisonError::into_inner);
            targets
                .into_iter()
                .filter(|target| {
                    let silent = owing.is_silent(target);
                    if silent {
                        owing.owe(key(target), &request, now.unwrap_or_else(Instant::now));
                    }
                    !silent
                })
                .collect()
        };
        let answers = self.send_all(sends.iter().map(|t| (t.as_str(), &*request)));
        let now = now.unwrap_or_else(Instant::now);
        for (target, answer) in sends.iter().zip(answers) {
            let counter = if answer.is_ok() {
                &self.sent
            } else {
                &self.failed
            };
            counter.fetch_add(1, Ordering::Relaxed);
            let mut owing = self.owing.lock().unwrap_or_else(PoisonError::into_inner);
            match answer {
                Ok(is_open) => {
                    owing.settle(&key(target));
                    drop(owing);
                    self.note(published.index, published.shard, target, is_open);
                }
                Err(LinkError) => owing.owe(key(target), &request, now),
            }
        }
    }

    /// Sends each request to its target, at most [`MAX_PARALLEL`] at once;
    /// the answers in order.
    fn send_all<'r>(
        &self,
        sends: impl Iterator<Item = (&'r str, &'r PushRequest)>,
    ) -> Vec<Result<bool, LinkError>> {
        // ALLOC: one entry a send, a publish's readers or a probe round's.
        let sends: Vec<(&str, &PushRequest)> = sends.collect();
        let mut answers = Vec::with_capacity(sends.len());
        for wave in sends.chunks(MAX_PARALLEL) {
            std::thread::scope(|scope| {
                // ALLOC: one thread a send, at most MAX_PARALLEL.
                let running: Vec<_> = wave
                    .iter()
                    .map(|&(target, request)| scope.spawn(move || self.link.send(target, request)))
                    .collect();
                answers.extend(
                    running
                        .into_iter()
                        .map(|send| send.join().unwrap_or(Err(LinkError))),
                );
            });
        }
        answers
    }

    /// Records whether a reader has a shard open, as it answered a push.
    fn note(&self, index: &str, shard: u32, reader: &str, open: bool) {
        let mut readers: BTreeSet<String> = self.open_readers(index, shard).into_iter().collect();
        if open {
            // ALLOC: one name a reader that has the shard open.
            readers.insert(reader.to_owned());
        } else {
            readers.remove(reader);
        }
        self.remember(index, shard, readers);
    }

    /// When the next probe of a silent reader is due.
    pub fn next_retry(&self) -> Option<Instant> {
        self.owing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_due()
    }

    /// Probes the silent readers due at `now`, at most [`MAX_PROBES`] of
    /// them: one owed push each. A reader that answers is sent the rest of
    /// what it is owed, until a send to it fails; one that runs out of probes
    /// and has left the membership is given up, and no longer counted as
    /// having any shard open.
    pub fn retry_due(&self, now: Instant) {
        let probes = self
            .owing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .probes(now, MAX_PROBES);
        if probes.is_empty() {
            return;
        }
        let answers = self.send_all(probes.iter().map(|(k, r)| (k.2.as_str(), &**r)));
        let mut rest = Vec::new();
        for (probe, answer) in probes.into_iter().zip(answers) {
            self.resent.fetch_add(1, Ordering::Relaxed);
            let (index, shard, reader) = (probe.0.0.clone(), probe.0.1, probe.0.2.clone());
            match answer {
                Ok(is_open) => {
                    self.note(&index, shard, &reader, is_open);
                    rest.extend(
                        self.owing
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .answered(&reader),
                    );
                }
                Err(LinkError) => {
                    let given_up = self
                        .owing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .unanswered(probe, now, self.targets.is_member(&reader));
                    if given_up.is_some() {
                        self.forget(&reader);
                    }
                }
            }
        }
        self.catch_up(rest, now);
    }

    /// Sends readers that answered a probe the rest of what they are owed, a
    /// wave at a time and at most [`MAX_CATCH_UP`] a round; a reader a send
    /// fails to is owed the rest again, not sent it, and so is what is past
    /// the round's bound, which waits for the next probe.
    fn catch_up(&self, rest: Vec<(OwedKey, Arc<PushRequest>)>, now: Instant) {
        let mut silent: BTreeSet<String> = BTreeSet::new();
        let mut rest = rest.into_iter().peekable();
        let mut sent = 0_usize;
        while rest.peek().is_some() {
            if sent >= MAX_CATCH_UP {
                let mut owing = self.owing.lock().unwrap_or_else(PoisonError::into_inner);
                for (key, request) in rest.by_ref() {
                    owing.owe(key, &request, now);
                }
                break;
            }
            // ALLOC: one wave, at most MAX_PARALLEL pushes.
            let mut wave = Vec::with_capacity(MAX_PARALLEL);
            while wave.len() < MAX_PARALLEL {
                let Some((key, request)) = rest.next() else {
                    break;
                };
                if silent.contains(&key.2) {
                    self.owing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .owe(key, &request, now);
                } else {
                    wave.push((key, request));
                }
            }
            sent = sent.saturating_add(wave.len());
            let answers = self.send_all(wave.iter().map(|(k, r)| (k.2.as_str(), &**r)));
            for ((key, request), answer) in wave.into_iter().zip(answers) {
                self.resent.fetch_add(1, Ordering::Relaxed);
                match answer {
                    Ok(is_open) => self.note(&key.0, key.1, &key.2, is_open),
                    Err(LinkError) => {
                        // ALLOC: one name a reader that failed again.
                        silent.insert(key.2.clone());
                        self.owing
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .owe(key, &request, now);
                    }
                }
            }
        }
    }

    /// Counts `reader` as having no shard open: it answered no probe.
    fn forget(&self, reader: &str) {
        let mut map = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, (_, readers)| {
            readers.remove(reader);
            !readers.is_empty()
        });
    }

    /// Keeps `open` as the readers of the shard that have it open. Past
    /// [`MAX_SHARDS`] the shard pushed to longest ago is forgotten.
    fn remember(&self, index: &str, shard: u32, open: BTreeSet<String>) {
        let mut map = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one key a shard, at most MAX_SHARDS.
        let key = (index.to_owned(), shard);
        if open.is_empty() {
            map.remove(&key);
            return;
        }
        if map.len() >= MAX_SHARDS && !map.contains_key(&key) {
            let oldest = map
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                map.remove(&oldest);
                self.evicted.fetch_add(1, Ordering::Relaxed);
            }
        }
        let used = self.used.fetch_add(1, Ordering::Relaxed);
        map.insert(key, (used, open));
    }

    /// The readers that answered, at the last push of the shard, that they
    /// have it open.
    pub fn open_readers(&self, index: &str, shard: u32) -> Vec<String> {
        let map = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one name a reader, a hot shard's few.
        map.get(&(index.to_owned(), shard))
            .map(|(_, open)| open.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// How many shards have a remembered open reader.
    pub fn remembered_shards(&self) -> usize {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Pushes of a publish answered.
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Pushes of a publish not answered.
    pub fn failed(&self) -> u64 {
        self.failed.load(Ordering::Relaxed)
    }

    /// Pushes sent to a reader that had left one unanswered: its probes,
    /// and what it was owed once it answered.
    pub fn resent(&self) -> u64 {
        self.resent.load(Ordering::Relaxed)
    }

    /// Unanswered pushes waiting to be sent again.
    pub fn owed(&self) -> usize {
        self.owing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Shards whose open readers were forgotten past [`MAX_SHARDS`].
    pub fn evicted(&self) -> u64 {
        self.evicted.load(Ordering::Relaxed)
    }

    /// Unanswered pushes given up on.
    pub fn abandoned(&self) -> u64 {
        self.owing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dropped()
    }
}

#[cfg(test)]
mod tests;
