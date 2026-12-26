//! A successor writer's keep of the commit it opens an `ebs` shard from
//! (docs/specs/ebs-accept, EA-iii design): copied from the nodes likely to
//! hold it (the predecessor while its lease is live, then the shard's
//! placement ranking), never the object store, pinned and recorded before
//! the shard opens; the gate's own memory then starts from that set, so
//! the first publish sends only what it adds. The nodes it copied from,
//! the predecessor's own copy among them, are let go of after that first
//! publish unless it asks them (EA-vi design U).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::copies::WriterCopy;
use oss_format::{CommitManifest, ShardRef};
use oss_transport::actions::copy_confirm::{
    CopyFile, MAX_CONFIRM_SOURCE_BYTES, MAX_CONFIRM_SOURCES, Refusal,
};

use super::plan::{Key, Remembered};
use super::{CopyGates, ShardGate, holder};

/// The longest a successor waits for the commit it opens from to be kept:
/// a keep that runs out is refused [`Refusal::Expired`] and the open is
/// retried, copying only what is not on disk yet.
pub const TAKEN_DEADLINE: Duration = Duration::from_secs(30);

/// The longest a hand-over's standby waits for its commit to be kept: the
/// keep runs inside the old holder's prepare call, so it stays well inside
/// that call's wait; one that runs out keeps no standby, and the open after
/// the hand-over keeps what is still missing.
pub const STANDBY_DEADLINE: Duration = Duration::from_secs(10);

/// Shards whose kept commit waits for their gate's first keep, at most: a
/// seed is planted as its shard opens (before the take's claim) and is
/// taken by that shard's first keep, so the few held are of shards opening
/// or opened and not published yet; one whose open failed is replaced by
/// the shard's next take or forgotten when full. Each holds the commit's extent list and at most
/// `MAX_CONFIRM_SOURCES` node ids of at most 64 bytes.
const SEEDS_MAX: usize = 4_096;

/// What a successor kept: its gate's base once the shard opened, and the
/// nodes it named as sources.
#[derive(Debug)]
pub struct TakenSeed(Remembered, Vec<String>);

/// What a successor kept and the nodes it copied from, by shard, until
/// its gate's first keep reads them.
#[derive(Debug, Default)]
pub(super) struct Seeds(Mutex<Vec<((String, u32), TakenSeed)>>);

impl Seeds {
    /// Remembers `kept` for shard `shard` of index `uuid`, in place of any
    /// earlier one; the oldest is forgotten when full (its gate then sends
    /// its first commit whole).
    fn put(&self, uuid: &str, shard: u32, kept: TakenSeed) {
        let mut seeds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seeds.retain(|((u, s), _)| !(u == uuid && *s == shard));
        if seeds.len() >= SEEDS_MAX {
            seeds.remove(0);
        }
        // ALLOC: one uuid and one entry (its extent list shared with the
        // keep's) a shard taken and not yet published, at most SEEDS_MAX.
        seeds.push(((uuid.to_owned(), shard), kept));
    }

    /// The key a successor kept shard `shard` of index `uuid` at, its seed
    /// left in place.
    pub(super) fn key_of(&self, uuid: &str, shard: u32) -> Option<super::plan::Key> {
        let seeds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seeds
            .iter()
            .find(|((u, s), _)| u == uuid && *s == shard)
            .map(|(_, TakenSeed(kept, _))| kept.key)
    }

    /// Takes what a successor kept for shard `shard` of index `uuid`, and
    /// the nodes it named as sources.
    pub(super) fn take(&self, uuid: &str, shard: u32) -> Option<(Remembered, Vec<String>)> {
        let mut seeds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = seeds
            .iter()
            .position(|((u, s), _)| u == uuid && *s == shard)?;
        let TakenSeed(kept, sources) = seeds.swap_remove(at).1;
        Some((kept, sources))
    }
}

impl CopyGates {
    /// Keeps the commit `value`, read from shard `at`'s register at version
    /// `generation`, before this node opens the shard as its writer at
    /// `term`: from `predecessor` while its lease is live, then the shard's
    /// ranked nodes, never the object store. Kept as the claim set at
    /// `term` and `generation`, the key a take's claim swaps the same
    /// commit back in at (a hand-over claims nothing: its first publish
    /// builds on the set as on any of its own): no other writer asks at it,
    /// so a set the deposed writer left over `generation` (an ask that
    /// failed, its files only on a node now gone) is never joined, and the
    /// claim then adds nothing.
    /// Holders key the same commit by the generation its swap was over, so
    /// a node that held it as a holder pins it twice until its next commit.
    /// Returns the seed to plant with [`Self::seed_taken`] once the shard
    /// opened.
    ///
    /// # Errors
    ///
    /// Why it was not kept: [`Refusal::Off`] with no keeper installed,
    /// [`Refusal::CopyFailed`] for a manifest that does not resolve, else
    /// the keeper's refusal.
    pub fn keep_taken(
        self: &Arc<Self>,
        at: &ShardRef<'_>,
        register: (&[u8], u64),
        (term, predecessor): (u64, Option<&str>),
    ) -> Result<TakenSeed, Refusal> {
        self.keep_as(
            at,
            register,
            (Some(term), predecessor),
            (false, TAKEN_DEADLINE),
        )
    }

    /// [`Self::keep_taken`] for a hand-over's standby, before the shard is
    /// handed here and so before its term is known: kept at the manifest's
    /// term and `generation`, where the old holder, live, keeps what it
    /// asks; asked in the bulk class, behind writers' asks, and waited for
    /// at most [`STANDBY_DEADLINE`]; counted apart from takes.
    ///
    /// # Errors
    ///
    /// As [`Self::keep_taken`].
    pub fn keep_standby(
        self: &Arc<Self>,
        at: &ShardRef<'_>,
        register: (&[u8], u64),
        holder: Option<&str>,
    ) -> Result<TakenSeed, Refusal> {
        self.keep_as(at, register, (None, holder), (true, STANDBY_DEADLINE))
    }

    fn keep_as(
        self: &Arc<Self>,
        at: &ShardRef<'_>,
        (value, generation): (&[u8], u64),
        (taker, predecessor): (Option<u64>, Option<&str>),
        (bulk, wait): (bool, Duration),
    ) -> Result<TakenSeed, Refusal> {
        let gate = self.for_shard(at.index, at.uuid, at.shard);
        let kept = CommitManifest::parse(value)
            .ok()
            .and_then(|manifest| Some((manifest.term, extents(&self.base, at, &manifest)?)))
            .ok_or(Refusal::CopyFailed)
            .and_then(|(term, all)| {
                let key = (taker.unwrap_or(term), generation);
                gate.keep_taken(key, &all, predecessor, (taker.is_some(), bulk, wait))
            });
        let s = &self.stats;
        let counter = match (kept.is_ok(), bulk) {
            (true, false) => &s.taken_kept,
            (false, false) => &s.taken_refused,
            (true, true) => &s.standby_kept,
            (false, true) => &s.standby_refused,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        kept
    }

    /// Hands shard `at`'s gate `seed`, the set its successor kept, for its
    /// first own keep; planted as the shard opens, before the take's claim
    /// keeps the writer's own copy over it.
    pub fn seed_taken(&self, at: &ShardRef<'_>, seed: TakenSeed) {
        self.own.seeds.put(at.uuid, at.shard, seed);
    }

    /// Whether this node can keep what it takes of a shard on node disks:
    /// its keeper and its local copies are installed.
    #[must_use]
    pub fn can_keep_taken(&self) -> bool {
        self.own.keep.get().is_some() && self.on_disks_store().is_some()
    }
}

/// The commit's extents sorted, each of known length; `None` when a file's
/// location does not resolve or its length is unknown.
fn extents(base: &str, at: &ShardRef<'_>, manifest: &CommitManifest) -> Option<Arc<[CopyFile]>> {
    // ALLOC: one extent a file of the commit, at most manifest::MAX_FILES.
    let mut files = Vec::with_capacity(manifest.files().len());
    for file in manifest.files() {
        let (key, offset) = at.blob_key(base, &file.name, &file.location).ok()?;
        files.push(CopyFile {
            key,
            offset,
            len: file.length?,
        });
    }
    files.sort_unstable();
    files.dedup();
    Some(files.into())
}

impl ShardGate {
    /// Keeps the commit at `key` whose extents are `all` from the nodes
    /// [`Self::taken_sources`] names, as `key`'s claim set when `claim`;
    /// the seed of this shard's first own keep.
    fn keep_taken(
        &self,
        key: Key,
        all: &Arc<[CopyFile]>,
        predecessor: Option<&str>,
        (claim, bulk, wait): (bool, bool, Duration),
    ) -> Result<TakenSeed, Refusal> {
        let g = &self.gates;
        let keep = g.own.keep.get().ok_or(Refusal::Off)?;
        let mut ask = holder::request(self, key, None, all.to_vec());
        ask.sources = self.taken_sources(predecessor);
        ask.bulk = bulk;
        ask.claim |= claim;
        keep.keep_taken(&ask, Instant::now().checked_add(wait))?;
        Ok(TakenSeed(
            Remembered {
                key,
                // ALLOC: an empty name, once a take.
                ephemeral: super::self_keep::OWN.to_owned(),
                files: Arc::clone(all),
            },
            ask.sources,
        ))
    }

    /// The nodes a successor copies from: `predecessor` first while its
    /// lease is live, then the shard's ranked search nodes, never this
    /// one, at most [`MAX_CONFIRM_SOURCES`] of at most
    /// [`MAX_CONFIRM_SOURCE_BYTES`] bytes each.
    pub(super) fn taken_sources(&self, predecessor: Option<&str>) -> Vec<String> {
        let g = &self.gates;
        let leases = g.leases.current();
        let now = (g.clock)();
        let rule = self.rule(&self.config());
        let live = |id: &&str| {
            leases
                .iter()
                .any(|l| l.node_id == *id && !l.revoked && !l.is_expired_at(now))
        };
        let first = predecessor.filter(live);
        let writer = WriterCopy::Node(first.unwrap_or(&g.node_id));
        let ranked = self.ranked(rule, writer, &leases, now);
        // ALLOC: at most MAX_CONFIRM_SOURCES ids of at most 64 bytes.
        let mut sources: Vec<String> = Vec::with_capacity(MAX_CONFIRM_SOURCES);
        for id in first.into_iter().chain(ranked) {
            if sources.len() == MAX_CONFIRM_SOURCES {
                break;
            }
            if id != g.node_id
                && !id.is_empty()
                && id.len() <= MAX_CONFIRM_SOURCE_BYTES
                && !sources.iter().any(|s| s == id)
            {
                // ALLOC: as above.
                sources.push(id.to_owned());
            }
        }
        sources
    }
}
