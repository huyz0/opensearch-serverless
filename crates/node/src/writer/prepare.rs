//! The new owner's side of a warm move: a writer about to hand a busy shard
//! to this node asks it to prepare the shard first, and this node restores
//! the shard's published commit into a standby and remembers the term and
//! commit generation it was asked for: the standby a short while, and the
//! prepare itself long enough that the hand-over's open never takes its own
//! head as a stranger's.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use oss_format::ShardRef;
use oss_mem::MemoryBudget;

use super::{Key, WriterRole, lock, now_millis};

pub(super) mod standby;

pub use standby::Standby;

/// How long a prepared shard's standby is kept when no transfer follows.
pub const PREPARED_MILLIS: u64 = 30_000;

/// How long a prepare is remembered when no open follows: the open of a
/// shard handed here reads it to adopt the head rather than take it.
pub const PREPARED_MARKER_MILLIS: u64 = 600_000;

/// The most standbys kept at once; a prepare past it keeps none.
pub const PREPARED_KEPT: usize = 32;

/// The most prepares remembered at once.
pub const PREPARED_MARKERS: usize = 1024;

/// The longest index name or uuid a prepare may name, in bytes; uuids are
/// 22 and index names at most 255.
pub const PREPARED_NAME_BYTES: usize = 255;

/// The most bytes one standby restores; a larger commit is prepared with no
/// standby and opens from the whole commit. The restore runs inside the
/// prepare's call, so this bounds it well inside the holder's 30 s deadline
/// (about 6 s at 20 MB/s).
pub const STANDBY_MAX_BYTES: u64 = 128 << 20;

/// The shards this node was asked to prepare.
pub(super) struct Prepared {
    shards: Mutex<HashMap<Key, Prep>>,
    /// How long a prepare is kept, in milliseconds.
    kept_millis: AtomicU64,
    /// How long a standby is kept, in milliseconds.
    standby_millis: AtomicU64,
    /// What standbys are charged to; none are restored without it.
    budget: OnceLock<MemoryBudget>,
    /// Handed-over shards opened from a standby, and from the whole commit.
    warm_opens: AtomicU64,
    cold_opens: AtomicU64,
}

impl Default for Prepared {
    fn default() -> Self {
        Self {
            shards: Mutex::default(),
            kept_millis: AtomicU64::new(PREPARED_MARKER_MILLIS),
            standby_millis: AtomicU64::new(PREPARED_MILLIS),
            budget: OnceLock::new(),
            warm_opens: AtomicU64::new(0),
            cold_opens: AtomicU64::new(0),
        }
    }
}

/// What a prepare named, until when it is kept, and its standby and until
/// when that is kept.
struct Prep {
    term: i64,
    generation: i64,
    /// The node that asked: the shard's holder, the first source of a
    /// shard on node disks.
    from: Option<String>,
    until: u64,
    standby: Option<(Standby, u64)>,
}

impl Prep {
    /// Drops what is past its time at `now`; whether the prepare stays.
    fn sweep(&mut self, now: u64) -> bool {
        if self
            .standby
            .as_ref()
            .is_some_and(|(_, until)| *until <= now)
        {
            self.standby = None;
        }
        self.until > now
    }

    fn standby(&self, now: u64) -> Option<&Standby> {
        self.standby
            .as_ref()
            .filter(|(_, until)| *until > now)
            .map(|(s, _)| s)
    }
}

impl WriterRole {
    /// Prepares shard `shard` of index `index_name`, incarnation
    /// `index_uuid`, held elsewhere at `term` with its commit at
    /// `generation`, for a hand-over to this node: restores the commit the
    /// register names into a standby when standbys have a budget, and
    /// answers this process's ephemeral id, or why not (no opener that takes
    /// heads, the shard held here already, a name too long, a newer term
    /// prepared, too many prepared, or no memory for the standby). A commit
    /// past `STANDBY_MAX_BYTES`, or one that cannot be read, is prepared
    /// with no standby. Past
    /// [`PREPARED_KEPT`] standbys the prepare keeps none, and the open that
    /// follows restores the whole commit.
    ///
    /// # Errors
    ///
    /// Why this node will not prepare the shard.
    pub fn prepare(
        &self,
        names: (&str, &str),
        shard: u32,
        term: i64,
        generation: i64,
    ) -> Result<String, String> {
        self.prepare_from(names, shard, (term, generation), None)
    }

    /// [`Self::prepare`] asked by node `from`, the shard's holder: the
    /// standby of a shard on node disks is kept from the nodes holding its
    /// commit, `from` first, and restored from this node's local copies
    /// (docs/specs/ebs-accept, EA-iii design D4), and the hand-over's open
    /// names `from` first again.
    ///
    /// # Errors
    ///
    /// As [`Self::prepare`].
    pub fn prepare_from(
        &self,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        (term, generation): (i64, i64),
        from: Option<&str>,
    ) -> Result<String, String> {
        let Some(opener) = self.opener.as_ref() else {
            return Err("this node takes no shard heads".to_owned());
        };
        let Some(ephemeral) = opener.ephemeral_id() else {
            return Err("this node takes no shard heads".to_owned());
        };
        if index_uuid.len() > PREPARED_NAME_BYTES || index_name.len() > PREPARED_NAME_BYTES {
            return Err("the index name or uuid is too long".to_owned());
        }
        if self.held(index_uuid, shard) {
            return Err("the shard is held here already".to_owned());
        }
        // An `ebs` shard handed here could not open: refused before the old
        // holder hands it over, from the index cache (no request). While an
        // old build is alive an index the cache lacks is read once: the
        // hand-over's open trusts this prepare and checks the fleet no more.
        let mut cached = self
            .routes
            .cached(index_name)
            .filter(|i| i.uuid == index_uuid);
        if cached.is_none()
            && let Some(why) = self.fleet_lacking_ebs()
        {
            cached = self
                .routes
                .index(index_name)
                .filter(|i| i.uuid == index_uuid);
            if cached.is_none() {
                // ALLOC: error path; one message.
                return Err(format!(
                    "[{index_name}][{shard}] could not be read while {why}"
                ));
            }
        }
        let ebs = cached.as_ref().is_some_and(|i| i.quorum_logged);
        let on_disks = cached.as_ref().is_some_and(|i| i.caps.local_copies);
        if let Some(why) = self.refuse_open(ebs) {
            // ALLOC: error path; one message.
            return Err(format!("[{index_name}][{shard}] {why}"));
        }
        // Nor while an old build is alive: the old holder keeps serving. A
        // quorum-logged `hybrid` index is refused too; a move is optional.
        if let Some(why) = self.refuse_fleet(index_name, shard, ebs) {
            return Err(why);
        }
        // ALLOC: one key a prepare, of at most PREPARED_NAME_BYTES.
        let key: Key = (index_uuid.to_owned(), shard);
        let room = self.room_for(&key, term, now_millis())?;
        // The restore runs outside the lock: it reads the store.
        let standby = match self.prepared.budget.get().filter(|_| room) {
            Some(budget) => {
                let at = ShardRef {
                    index: index_name,
                    uuid: index_uuid,
                    shard,
                };
                let budget = (budget, STANDBY_MAX_BYTES);
                if on_disks {
                    opener.standby_on_disks(self, &at, budget, from)?
                } else {
                    opener.standby(&at, budget)?
                }
            }
            None => None,
        };
        let now = now_millis();
        let kept = self.prepared.kept_millis.load(Ordering::Relaxed);
        let standby_kept = self
            .prepared
            .standby_millis
            .load(Ordering::Relaxed)
            .min(kept);
        let mut shards = lock(&self.prepared.shards);
        // Checked again under the lock the entry goes in by: a prepare that
        // raced this one, or an open of the shard, wins.
        // A standby restored while others filled the cap is dropped, after
        // the lock is let go.
        let room = Self::room_in(&mut shards, &key, term, now)?;
        if self.held(index_uuid, shard) {
            return Err("the shard is held here already".to_owned());
        }
        let (standby, spare) = if room {
            (standby, None)
        } else {
            (None, standby)
        };
        shards.insert(
            key,
            Prep {
                term,
                generation,
                // ALLOC: one node id a prepare, at most PREPARED_MARKERS.
                from: from.map(str::to_owned),
                until: now.saturating_add(kept),
                standby: standby.map(|s| (s, now.saturating_add(standby_kept))),
            },
        );
        drop(shards);
        drop(spare);
        // ALLOC: the id, once an answer.
        Ok(ephemeral.to_owned())
    }

    /// Whether `key` may be prepared at `term` now, and whether a standby
    /// may be restored for it.
    fn room_for(&self, key: &Key, term: i64, now: u64) -> Result<bool, String> {
        Self::room_in(&mut lock(&self.prepared.shards), key, term, now)
    }

    /// As [`Self::room_for`], over the entries: what is past its time is
    /// dropped first, a live entry at a newer term refuses, a new key past
    /// [`PREPARED_MARKERS`] refuses, and a standby is allowed while fewer
    /// than [`PREPARED_KEPT`] other keys hold one.
    fn room_in(
        shards: &mut HashMap<Key, Prep>,
        key: &Key,
        term: i64,
        now: u64,
    ) -> Result<bool, String> {
        shards.retain(|_, p| p.sweep(now));
        match shards.get(key) {
            Some(p) if p.term > term => {
                return Err("the shard is prepared at a newer term".to_owned());
            }
            None if shards.len() >= PREPARED_MARKERS => {
                return Err("too many shards are being prepared here".to_owned());
            }
            _ => {}
        }
        let standbys = shards
            .iter()
            .filter(|(k, p)| *k != key && p.standby.is_some())
            .count();
        Ok(standbys < PREPARED_KEPT)
    }

    /// Holds `shard` of `index` when its head was handed to this node: a
    /// reader that asks the node the head names about a shard handed to it,
    /// before any write opened it, has it opened, so the reader is answered
    /// how far its writes went rather than "not this node's". Nothing is read
    /// for a shard not prepared here, one head read for one prepared but not
    /// handed over, and a head that was not handed here is never taken. An
    /// open already running for the shard is not waited for: the asker is
    /// answered "not this node's", which refuses its search, rather than park
    /// a transport thread.
    pub fn hold_handed(&self, index: &oss_writer::bulk::IndexInfo, shard: u32) -> bool {
        if self.held(&index.uuid, shard) {
            return true;
        }
        let Some(opener) = self.opener.as_ref() else {
            return false;
        };
        if self.prepared(&index.uuid, shard).is_none() {
            return false;
        }
        let _opening = match self.opening.stripe(&index.uuid, shard).try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        self.held(&index.uuid, shard) || opener.open_handed(self, index, shard).unwrap_or(false)
    }

    /// Opens shard `shard` of the index named, on the word of the node that
    /// handed its head here: `head` (its bytes, as that node wrote it) and
    /// the commit register's `generation` as that node last wrote it. As
    /// [`Self::hold_handed`], but only from a standby kept for it, the head
    /// the word's rather than read,
    /// and the commit is the standby's when the standby was restored at
    /// that generation, so the open reads neither. Answers whether the
    /// shard is held here. A shard not prepared here, or a head that does
    /// not parse or does not name this process at the prepared term plus
    /// one, is not opened. An open already running under the shard's lock,
    /// or an admission under way, is not waited for: the old holder waits
    /// on this answer with the shard's writes held back, and the shard's
    /// first write opens it instead.
    pub fn take_handed(
        &self,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        head: &[u8],
        generation: Option<u64>,
    ) -> bool {
        if self.held(index_uuid, shard) {
            return true;
        }
        let Some(opener) = self.opener.as_ref() else {
            return false;
        };
        let Some((prepared_term, _)) = self.prepared(index_uuid, shard) else {
            return false;
        };
        // With no standby the open is a whole commit's restore: left to the
        // shard's first write, not run while the holder waits.
        if self.standby_of(index_uuid, shard).is_none() {
            return false;
        }
        let Ok(head) = oss_format::ShardHead::parse(head) else {
            return false;
        };
        // Checked before the index is looked up: a word that cannot be
        // this process's reads nothing. The open checks the whole head.
        let maybe_ours = head.owner_ephemeral_id.as_deref() == opener.ephemeral_id()
            && head.index_uuid.as_deref() == Some(index_uuid)
            && head.writers.is_empty()
            && head.term == prepared_term.saturating_add(1);
        if !maybe_ours {
            return false;
        }
        let Some(index) = self.index_info(index_name).filter(|i| i.uuid == index_uuid) else {
            return false;
        };
        // Not waited for, as at a reader's ask: the holder waits on this
        // answer with the shard's writes held back.
        let _opening = match self.opening.stripe(index_uuid, shard).try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        self.held(index_uuid, shard)
            || opener
                .open_handed_as(self, &index, shard, head, generation)
                .unwrap_or(false)
    }

    /// The term and commit generation shard `shard` of `index_uuid` was
    /// prepared for, when it was and that is not yet expired.
    pub fn prepared(&self, index_uuid: &str, shard: u32) -> Option<(i64, i64)> {
        let now = now_millis();
        let shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup.
        shards
            .get(&(index_uuid.to_owned(), shard))
            .filter(|p| p.until > now)
            .map(|p| (p.term, p.generation))
    }

    /// The node that asked to prepare shard `shard` of `index_uuid`, when it
    /// was prepared, that is not expired and the asker was named.
    pub(in crate::writer) fn prepared_from(&self, index_uuid: &str, shard: u32) -> Option<String> {
        let now = now_millis();
        let shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup, and the id.
        shards
            .get(&(index_uuid.to_owned(), shard))
            .filter(|p| p.until > now)
            .and_then(|p| p.from.clone())
    }

    /// The register generation and bytes of the standby of shard `shard` of
    /// `index_uuid`, when it was prepared with one and that is not expired.
    pub fn standby_of(&self, index_uuid: &str, shard: u32) -> Option<(u64, usize)> {
        let now = now_millis();
        let shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup.
        shards
            .get(&(index_uuid.to_owned(), shard))
            .filter(|p| p.until > now)
            .and_then(|p| p.standby(now))
            .map(|s| (s.generation, s.reserved.bytes()))
    }

    /// Drops the prepares and standbys whose time is up, returning the
    /// standbys' memory: the publish timer's call.
    pub fn drop_expired_prepares(&self) {
        let now = now_millis();
        lock(&self.prepared.shards).retain(|_, p| p.sweep(now));
    }

    /// Takes the standby of shard `shard` of `index_uuid` out, when it was
    /// prepared with one that is not expired; the prepare stays until the
    /// shard opens, so an open that fails is tried again the same way.
    pub(in crate::writer) fn take_standby(&self, index_uuid: &str, shard: u32) -> Option<Standby> {
        let now = now_millis();
        let mut shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup.
        let prep = shards.get_mut(&(index_uuid.to_owned(), shard))?;
        prep.standby
            .take()
            .filter(|(_, until)| *until > now)
            .map(|(s, _)| s)
    }

    /// Forgets the prepare of shard `shard` of `index_uuid`: the shard is
    /// open here, however it was opened.
    pub(in crate::writer) fn forget_prepared(&self, index_uuid: &str, shard: u32) {
        let mut shards = lock(&self.prepared.shards);
        if shards.is_empty() {
            return;
        }
        // ALLOC: one key for the lookup, only when a prepare is kept.
        shards.remove(&(index_uuid.to_owned(), shard));
    }

    /// Counts a handed-over shard's open: from its standby, or from the
    /// whole commit.
    pub(in crate::writer) fn note_transfer_open(&self, warm: bool) {
        let counter = if warm {
            &self.prepared.warm_opens
        } else {
            &self.prepared.cold_opens
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// How many handed-over shards this role opened from a standby, and how
    /// many from their whole commit.
    pub fn transfer_opens(&self) -> (u64, u64) {
        (
            self.prepared.warm_opens.load(Ordering::Relaxed),
            self.prepared.cold_opens.load(Ordering::Relaxed),
        )
    }

    /// Keeps a prepare `millis` when no open follows, rather than
    /// `PREPARED_MARKER_MILLIS`; for prepares made from now on. A standby
    /// is never kept longer than its prepare.
    pub fn set_prepared_millis(&self, millis: u64) {
        self.prepared.kept_millis.store(millis, Ordering::Relaxed);
    }

    /// Keeps a prepared shard's standby `millis` when no transfer follows,
    /// rather than `PREPARED_MILLIS`; for prepares made from now on.
    pub fn set_standby_millis(&self, millis: u64) {
        self.prepared
            .standby_millis
            .store(millis, Ordering::Relaxed);
    }

    /// Charges standbys to `budget`'s open-indexes pool; until this is
    /// called a prepare restores none. Only the first call counts.
    pub fn set_standby_budget(&self, budget: &MemoryBudget) {
        let _ = self.prepared.budget.set(budget.clone());
    }
}
