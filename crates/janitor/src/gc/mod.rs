//! The garbage collector: segment blobs no commit names.
//!
//! Ported from the shell's `reconcile/GarbageCollector.java` (`sweepShard`).
//! [`Collector::sweep`] judges one shard. The rule, the Java's whole safety
//! argument: a blob is deleted only when it is in a term container strictly
//! older than the published manifest's term (publishing is not atomic, so
//! the live term holds files not yet named) **and** nothing names it, not
//! the manifest (a failover inherits files, so a live commit routinely names
//! older terms' blobs) and not a pin. A blob must also have been seen so by
//! the sweep before: a reader serves the commit it opened until its next
//! backstop, and what that commit no longer names is exactly what is
//! collectable.
//! A listing here is one shard's, priced like a PUT.

mod checkpoint;
mod memory;
mod pins;
mod point_in_time;
mod snapshot_pins;
mod terms;

pub use checkpoint::Checkpoint;
pub use memory::Memory;
use memory::{Scope, Seen};
pub use pins::{Pinned, Pins};
pub use point_in_time::PointInTimePins;
pub use snapshot_pins::SnapshotPins;

use std::collections::{BTreeMap, HashSet};

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, MAX_LIST_KEYS};
use oss_format::{CommitManifest, ShardRef};

use crate::JanitorError;

/// How a sweep behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Count what would be deleted and delete nothing
    /// ([`crate::settings::DRY_RUN`]).
    pub dry_run: bool,
    /// How long, in the clock's milliseconds, a blob must have been seen
    /// unreferenced before it may go, on top of the two sightings. Zero is a
    /// pure pass count.
    pub minimum_unreferenced_millis: i64,
    /// The most unreferenced blobs a sweep watches or deletes at once;
    /// blobs past it are judged by later sweeps. Bounds the memory.
    pub max_watched: usize,
    /// The most blob keys the pins may name for one shard; more is as if
    /// they said [`Pinned::Everything`], so nothing is deleted.
    pub max_pinned: usize,
    /// How long a sweep may judge from [`Memory`]'s scope before it lists the
    /// shard again, in the clock's milliseconds. Zero lists every sweep. A
    /// fenced zombie's late write into an older term waits this long.
    pub relist_after_millis: i64,
}

/// What kind of sweep this was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The shard was judged.
    Swept,
    /// The shard has no manifest: a writer may be mid-first-publish, and
    /// nothing was listed.
    NoCommit,
    /// The pins could not say what they hold: nothing was deleted, and the
    /// memory is as it was.
    Pinned,
}

/// What one sweep of one shard did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sweep {
    /// How the sweep went.
    pub outcome: Outcome,
    /// The keys deleted.
    pub deleted: Vec<String>,
    /// The keys a dry run would have deleted.
    pub would_delete: Vec<String>,
    /// The blobs now being watched: unreferenced, not yet deletable.
    pub watching: usize,
    /// Whether the sweep listed the shard, or judged from the scope.
    pub listed: bool,
    /// The blobs of an older term that only a pin kept: no live commit
    /// names them, a view or snapshot does. A caller that judged them under
    /// a pin snapshot it reused sweeps the shard again under a fresh one.
    pub pin_kept: usize,
}

/// Whether a blob first seen at `since` is old enough to delete at `now`.
fn aged_since(since: i64, now: i64, config: &Config) -> bool {
    now.saturating_sub(since) >= config.minimum_unreferenced_millis
}

impl Sweep {
    fn empty(outcome: Outcome) -> Self {
        Self {
            outcome,
            deleted: Vec::new(),
            would_delete: Vec::new(),
            watching: 0,
            listed: false,
            pin_kept: 0,
        }
    }
}

/// Sweeps shards of one deployment.
pub struct Collector<'a> {
    store: &'a dyn BlobStore,
    /// Where commit registers are read, when not the object store's own.
    registers: Option<&'a dyn StateStore>,
    base: &'a str,
    pins: &'a dyn Pins,
    clock: &'a dyn Fn() -> i64,
    config: Config,
    snapshot_seq: Option<u64>,
    compact_fence: Option<&'a dyn Fn() -> bool>,
    checkpoints: bool,
}

impl<'a> Collector<'a> {
    /// A collector over `store` under `base`, reading the time from `clock`.
    pub fn new(
        store: &'a dyn BlobStore,
        base: &'a str,
        pins: &'a dyn Pins,
        clock: &'a dyn Fn() -> i64,
        config: Config,
    ) -> Self {
        Self {
            store,
            registers: None,
            base,
            pins,
            clock,
            config,
            snapshot_seq: None,
            compact_fence: None,
            checkpoints: false,
        }
    }

    /// Reads the shards' commit registers from `registers`, the
    /// deployment's register store, instead of the object store's own.
    #[must_use]
    pub fn with_registers(mut self, registers: &'a dyn StateStore) -> Self {
        self.registers = Some(registers);
        self
    }

    /// Protect [Checkpoint] slots on every sweep of standalone shards.
    #[must_use]
    pub fn with_checkpoints(mut self) -> Self {
        self.checkpoints = true;
        self
    }

    /// Runs the sweeps under the pin snapshot numbered `seq`. A blob seen
    /// unreferenced under snapshot k is then deleted only under a snapshot
    /// numbered above k, however long the snapshot is kept and whatever the
    /// wall clock does: a snapshot that is later in number was read after
    /// the sighting. Without it a blob's age is judged by the clock alone.
    #[must_use]
    pub fn under_snapshot(mut self, seq: u64) -> Self {
        self.snapshot_seq = Some(seq);
        self
    }

    /// Judges snapshots' compact blobs (`t=<term>/<stem>~<hex>.seg`) in
    /// every term, the live one included, by the same rules, and deletes
    /// one only while `fresh` answers true right before the delete. The
    /// caller answers true only while the pins it swept under were read
    /// recently enough that a take which found the blob present will look
    /// for it again after this delete (docs/specs/ebs-snapshots). Without
    /// it, only older terms are judged, compact blobs among them.
    #[must_use]
    pub fn with_compact_fence(mut self, fresh: &'a dyn Fn() -> bool) -> Self {
        self.compact_fence = Some(fresh);
        self
    }

    /// Whether the sweep judges `key` at all.
    fn judged(&self, key: &str, path: &str, live: u64) -> bool {
        terms::is_older_term_blob(key, path, live)
            || (self.compact_fence.is_some() && terms::is_compact_blob(key, path))
    }

    /// Sweeps `shard`: reads its manifest into `buf` (a pooled buffer big
    /// enough for one), asks the pins, lists its storage path and deletes
    /// what the rule allows.
    ///
    /// # Errors
    ///
    /// [`JanitorError`] for a store failure, a manifest that is malformed or
    /// does not fit `buf`, or pins that cannot be read. Nothing is deleted
    /// before the listing, and a failed delete leaves `memory` as it was.
    pub fn sweep(
        &self,
        shard: ShardRef<'_>,
        memory: &mut Memory,
        buf: &mut [u8],
    ) -> Result<Sweep, JanitorError> {
        let path = shard.base_path(self.base)?;
        let now = (self.clock)();
        // The manifest first, then the pins, then the listing: a pin made
        // while this sweep runs reads this manifest or a later one, so its
        // files cannot be orphans of the commit this sweep observed.
        let key = shard.manifest_key(self.base)?;
        let read = match self.registers {
            Some(registers) => registers.read(&key, buf)?,
            None => self.store.read_register(&key, buf)?,
        };
        let Some(read) = read else {
            return Ok(Sweep::empty(Outcome::NoCommit));
        };
        let manifest = CommitManifest::parse(buf.get(..read.len).unwrap_or_default())?;
        let live_term = manifest.term;
        // ALLOC: one key a file the manifest names, at most the manifest's file limit.
        let mut referenced: HashSet<String> = HashSet::new();
        for extent in shard.resolve(self.base, &manifest)? {
            referenced.insert(extent.key);
        }
        // ALLOC: one key a blob a pin names, bounded by `max_pinned`.
        let mut pinned_keys: HashSet<String> = HashSet::new();
        match self.pins.pinned(&shard)? {
            Pinned::Everything => return Ok(Sweep::empty(Outcome::Pinned)),
            Pinned::Blobs(keys) if keys.len() > self.config.max_pinned => {
                return Ok(Sweep::empty(Outcome::Pinned));
            }
            Pinned::Blobs(keys) => pinned_keys.extend(keys),
        }

        let empty = BTreeMap::new();
        let before = memory.seen(&path).unwrap_or(&empty);
        let seq = self.snapshot_seq;
        let eligible = |seen: Seen| {
            seq.is_none_or(|current| seen.under < current)
                && aged_since(seen.since, now, &self.config)
        };
        let mut retirement = None;
        if self.checkpoints
            && before.iter().any(|(key, seen)| {
                eligible(*seen) && !referenced.contains(key) && !pinned_keys.contains(key)
            })
        {
            let slot = Checkpoint::new(self.store, self.base, shard)?;
            let slot = match self.registers {
                Some(registers) => slot.with_registers(registers),
                None => slot,
            };
            if let Some(record) =
                slot.inspect(buf, &mut pinned_keys, self.config.max_pinned, |key| {
                    before.contains_key(key)
                })?
            {
                retirement = Some((slot, record));
            }
        }
        // ALLOC: one entry a blob seen unreferenced and not yet deletable,
        // bounded by the shard's unreferenced blobs.
        let mut watching: BTreeMap<String, Seen> = BTreeMap::new();
        // ALLOC: one key a blob to delete this sweep, same bound.
        let mut due: Vec<String> = Vec::new();
        let mut pin_kept = 0usize;
        let mut judge = |key: &str| {
            if !self.judged(key, &path, live_term) || referenced.contains(key) {
                return;
            }
            if pinned_keys.contains(key) {
                pin_kept = pin_kept.saturating_add(1);
                return;
            }
            let first = before.get(key).copied();
            let aged = first.is_some_and(eligible);
            // The cap holds for every blob but one already due, so a
            // lowered cap shrinks the memory and an aged blob is never starved.
            if watching.len() >= self.config.max_watched && !aged {
                return;
            }
            if aged {
                due.push(key.to_owned());
            }
            let seen = first.unwrap_or(Seen {
                since: now,
                under: seq.unwrap_or(0),
            });
            watching.insert(key.to_owned(), seen);
        };
        let scope = memory.scope(&path).filter(|scope| {
            scope.term == live_term
                && now >= scope.listed_at
                && now.saturating_sub(scope.listed_at) < self.config.relist_after_millis
        });
        let listed = scope.is_none();
        let listed_at = scope.map_or(now, |scope| scope.listed_at);
        if let Some(scope) = scope {
            // The names the manifest or a pin gave last time and the watched
            // ones: what a listing would have found worth judging.
            for key in &scope.names {
                judge(key);
            }
            for key in before.keys().filter(|key| !scope.names.contains(*key)) {
                judge(key);
            }
        } else {
            let mut start_after: Option<String> = None;
            loop {
                let mut last: Option<String> = None;
                // LIST: one shard's storage path, a page of 1,000 keys at a
                // time; the cost scales with the shard's blobs, and happens at
                // most once an hour and at each new term.
                let page = self.store.list_prefix(
                    &path,
                    start_after.as_deref(),
                    MAX_LIST_KEYS,
                    &mut |key, _| {
                        last = Some(key.to_owned());
                        judge(key);
                    },
                )?;
                if !page.truncated {
                    break;
                }
                start_after = last;
                if start_after.is_none() {
                    break;
                }
            }
        }

        let mut sweep = Sweep::empty(Outcome::Swept);
        if self.config.dry_run {
            // What a dry run would delete stays watched, so the sweep after
            // the switch flips deletes it at once.
            sweep.would_delete = due;
        } else {
            // Compact blobs wait, still watched, while the fence is shut.
            if let Some(fresh) = self.compact_fence
                && due.iter().any(|key| terms::is_compact_blob(key, &path))
                && !fresh()
            {
                due.retain(|key| !terms::is_compact_blob(key, &path));
            }
            if !due.is_empty()
                && let Some((slot, record)) = retirement
            {
                slot.retire(record, &due)?;
            }
            let keys: Vec<&str> = due.iter().map(String::as_str).collect();
            self.store.delete_many(&keys)?;
            for key in &due {
                watching.remove(key);
            }
            sweep.deleted = due;
        }
        sweep.watching = watching.len();
        sweep.listed = listed;
        sweep.pin_kept = pin_kept;
        // ALLOC: one key a blob the manifest or a pin names in an older term,
        // bounded by the manifest's file limit and the pins' cap, and one a
        // watched blob.
        let names: HashSet<String> = referenced
            .into_iter()
            .chain(pinned_keys)
            .filter(|key| self.judged(key, &path, live_term))
            .chain(watching.keys().cloned())
            .collect();
        memory.set(
            &path,
            watching,
            Scope {
                term: live_term,
                listed_at,
                names,
            },
        );
        Ok(sweep)
    }
}
