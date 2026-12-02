//! Skipping the cold shards a search's query rules out, from the pruning
//! digest each commit carries, before any of them is opened
//! (`serverless.search.prune.enabled`, docs/adr/0109).
//!
//! Only a shard not open here is judged: an open one answers without a
//! request. Its commit register is read (the open that may follow reuses
//! it), its digest judged against the query as the shard would lower it,
//! and only a shard the digest rules out has its head read, uncached. It is
//! skipped only when that head names no owner and no writer, carries the
//! index's uuid, and is at the commit's term: no write the commit lacks can
//! exist. A head read after the register that had moved on would carry a
//! later term or an owner. When every shard would be skipped, one is
//! searched, so the answer keeps its shape.

use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
use oss_coordinator::fanout::{self, TaskError};
use oss_format::PruningDigest;
use oss_reader::IndexMeta;
use oss_reader::dsl::SearchSource;
use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

use super::SearchService;
use super::open_shard::set_key;
use super::plan::PlanReads;

#[path = "search_prune_kept.rs"]
mod kept;
pub(crate) use kept::Kept;
use kept::KeptShard;

/// `serverless.search.prune.enabled`: whether a search skips the cold shards
/// whose commit's digest rules its query out. Default `false` until its
/// cost is measured: a judged shard the digest does not rule out costs
/// nothing more, one it does costs its register and head instead of an
/// open, and one ruled out but owned costs one head GET more. Dynamic.
pub const PRUNE_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.search.prune.enabled",
    false,
    Scope::Node,
    "Skip the shards not open on the node whose commit's pruning digest rules \
     the search's query out, before opening them.",
)
.dynamic();

/// `serverless.search.prune.keep_millis`: how long a pruning search's
/// descriptor read, and a skipped shard's quiet head, stand in for reading
/// them again. A verified digest needs no register read at any keep; at 0
/// the descriptor and heads are read every search. The default matches how
/// long a released head's verdict is kept for freshness. Dynamic.
pub const PRUNE_KEEP_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.prune.keep_millis",
    2_000,
    0,
    60_000,
    Scope::Node,
    "How long, in milliseconds, pruning keeps an index's descriptor and a \
     skipped shard's quiet head before reading them again.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[PRUNE_ENABLED.setting(), PRUNE_KEEP_MILLIS.setting()];

/// The most registers or heads a judgement reads at a time.
const READ_CONCURRENCY: usize = 16;

/// A cold shard being judged: where it is in the search, and what it needs.
struct Judged<'a> {
    at: usize,
    shard: u32,
    descriptor: &'a [u8],
}

/// A cold shard whose digest rules the query out, waiting on its head: the
/// commit's term, and what to keep of it when the head is quiet (`None`
/// when what is kept already holds it).
struct Excluded {
    at: usize,
    term: u64,
    keep: Option<KeptShard>,
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Whether searches skip the shards their query rules out, by the
    /// setting: the cluster register's, else the node's, else off.
    pub fn prune_enabled(&self) -> bool {
        self.node_bool(&PRUNE_ENABLED)
    }

    /// How long pruning keeps a descriptor and a quiet head, by the setting.
    fn prune_keep(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.node_int(&PRUNE_KEEP_MILLIS)).unwrap_or(0))
    }

    /// What pruning keeps between searches.
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.prune_kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Which of `members` a search of `source` skips, in order: none when the
    /// setting is off, the search is not one a skipped shard leaves
    /// unchanged, or it visits one shard. The registers read are kept in
    /// `reads` for the opens that follow.
    pub(super) fn pruned(
        &self,
        members: &[(&str, u32)],
        source: &SearchSource,
        reads: &mut PlanReads,
    ) -> Vec<bool> {
        // ALLOC: one flag a shard visited, at most the search's shard cap.
        let mut skip = vec![false; members.len()];
        if members.len() < 2 || !oss_reader::prune_judge::judgeable(source) || !self.prune_enabled()
        {
            return skip;
        }
        let keep = self.prune_keep();
        let now = Instant::now();
        let judged_only = self.read_cold_descriptors(members, reads, keep, now);
        let analyzer = Analyzer::standard(None);
        let rules_out = |meta: &IndexMeta, digest: &PruningDigest| {
            oss_reader::prune_judge::excludes(
                source.query.as_ref(),
                &meta.mapping,
                &analyzer,
                source.now_millis,
                digest,
            )
        };
        // ALLOC: one entry a cold shard the digest rules out.
        let mut excluded: Vec<Excluded> = Vec::new();
        // ALLOC: one entry a cold shard judged, at most the search's shard cap.
        let mut unread: Vec<Judged<'_>> = Vec::new();
        for judged in self.cold(members, reads) {
            let Some((index, shard)) = members.get(judged.at).copied() else {
                continue;
            };
            let kept = self.kept().shard(index, shard).cloned();
            match (kept, reads.meta(index)) {
                (Some(kept), Some(meta))
                    if kept.verified && kept.uuid == meta.uuid && rules_out(meta, &kept.digest) =>
                {
                    if kept.quiet_within(keep, now) {
                        if let Some(slot) = skip.get_mut(judged.at) {
                            *slot = true;
                        }
                    } else {
                        excluded.push(Excluded {
                            at: judged.at,
                            term: kept.term,
                            keep: None,
                        });
                    }
                }
                _ => unread.push(judged),
            }
        }
        // A kept quiet sight verifies a register only when it came first:
        // one another search took during the read proves nothing of it.
        let registers_from = Instant::now();
        for (at, register) in self.read_registers(&unread) {
            let Some(&(index, shard)) = members.get(at) else {
                continue;
            };
            // A register that failed to read: searched.
            let Some(register) = register else { continue };
            let ruled_out = register.as_ref().and_then(|bytes| {
                let c = oss_reader::committed(bytes).ok()?;
                let meta = reads.meta(index)?;
                let digest = c.digest?;
                rules_out(meta, &digest).then(|| (c.term, digest, bytes.len(), Arc::clone(meta)))
            });
            match ruled_out {
                Some((term, digest, size, meta)) => {
                    let mut kept = self.kept();
                    // Read after a head seen quiet at its term: verified.
                    let quiet = kept.quiet_before(index, shard, &meta.uuid, term, registers_from);
                    let fresh = KeptShard::new(
                        &meta.uuid,
                        term,
                        digest,
                        quiet.is_some(),
                        quiet.unwrap_or((now, now)),
                        size,
                    );
                    if fresh.verified && fresh.quiet_within(keep, now) {
                        kept.keep_shard(index, shard, fresh);
                        if let Some(slot) = skip.get_mut(at) {
                            *slot = true;
                        }
                    } else {
                        excluded.push(Excluded {
                            at,
                            term,
                            keep: Some(fresh),
                        });
                    }
                }
                None => self.kept().forget_shard(index, shard),
            }
            reads.keep_register(index, shard, register);
        }
        self.read_heads(members, reads, excluded, &mut skip);
        if skip.iter().all(|s| *s)
            && let Some(first) = skip.first_mut()
        {
            *first = false;
        }
        self.refresh_opened(members, &mut skip, &judged_only, reads);
        skip
    }

    /// Reads the head of each shard of `excluded`, every one at once, and
    /// marks it skipped in `skip` when quiet at its commit's term: no owner,
    /// no writer, and its index's uuid. A quiet one is kept as seen quiet,
    /// any other forgotten.
    fn read_heads(
        &self,
        members: &[(&str, u32)],
        reads: &PlanReads,
        excluded: Vec<Excluded>,
        skip: &mut [bool],
    ) {
        if excluded.is_empty() {
            return;
        }
        let started = Instant::now();
        let heads = fanout::run(READ_CONCURRENCY, &excluded, |e| {
            let Some((index, shard)) = members.get(e.at) else {
                return Ok(None);
            };
            match reads.descriptor(index) {
                Some(descriptor) => {
                    oss_reader::read_shard_head(&self.store, &self.base, descriptor, *shard)
                }
                None => Ok(None),
            }
        });
        let done = Instant::now();
        for (e, head) in excluded.into_iter().zip(heads) {
            let Some(&(index, shard)) = members.get(e.at) else {
                continue;
            };
            let Some(meta) = reads.meta(index) else {
                continue;
            };
            let quiet = match head {
                Ok(Some(head)) => {
                    head.owner_node_id.is_none()
                        && head.writers.is_empty()
                        && head.index_uuid.as_deref() == Some(meta.uuid.as_str())
                        && u64::try_from(head.term).is_ok_and(|t| t == e.term)
                }
                Ok(None) | Err(TaskError::Failed(_) | TaskError::Panicked) => false,
            };
            let mut kept = self.kept();
            match (quiet, e.keep) {
                (true, Some(mut fresh)) => {
                    fresh.quiet_at = started;
                    fresh.quiet_done = done;
                    kept.keep_shard(index, shard, fresh);
                }
                (true, None) => kept.seen_quiet(index, shard, &meta.uuid, e.term, (started, done)),
                (false, _) => kept.forget_shard(index, shard),
            }
            if let Some(slot) = skip.get_mut(e.at) {
                *slot = quiet;
            }
        }
    }

    /// Reads the commit register of each of `judged`, every one at once: by
    /// its place in the search, `None` for one of a bucket or one that
    /// failed to read (searched), else the register, `None` when absent.
    fn read_registers(&self, judged: &[Judged<'_>]) -> Vec<(usize, Option<Option<Vec<u8>>>)> {
        let read = fanout::run(
            READ_CONCURRENCY,
            judged,
            |j| match oss_reader::register_key(j.descriptor, &self.base, j.shard)? {
                Some(key) => oss_reader::read_commit_register(&self.store, &key).map(Some),
                None => Ok(None),
            },
        );
        judged
            .iter()
            .zip(read)
            // ALLOC: one entry a cold shard judged.
            .map(|(j, outcome)| (j.at, outcome.ok().flatten()))
            .collect()
    }

    /// Finds the descriptor of each index of `members` that has a shard not
    /// open here: one the plan read, else one kept younger than `keep`,
    /// else read now, every one at once. Each the plan read or read now is
    /// kept. One that fails is left unread, and its shards are searched.
    /// Answers the indexes whose descriptor came from what was kept.
    fn read_cold_descriptors<'m>(
        &self,
        members: &[(&'m str, u32)],
        reads: &mut PlanReads,
        keep: Duration,
        now: Instant,
    ) -> Vec<&'m str> {
        // ALLOC: one name an index judged from what was kept, at most the search's index cap.
        let mut from_kept: Vec<&str> = Vec::new();
        // ALLOC: one name an index to read, at most the search's index cap.
        let mut wanted: Vec<&str> = Vec::new();
        // ALLOC: one name an index the plan read, at most the search's index cap.
        let mut planned: Vec<&str> = Vec::new();
        for (index, shard) in members {
            if wanted.contains(index) || planned.contains(index) {
                continue;
            }
            if reads.meta(index).is_some() {
                planned.push(index);
                continue;
            }
            if self.lock().peek(&set_key(index, *shard)).is_some() {
                continue;
            }
            match self.kept().index(index, keep, now) {
                Some((bytes, meta)) => {
                    reads.keep_descriptor(index, bytes, meta);
                    from_kept.push(index);
                }
                None => wanted.push(index),
            }
        }
        let read = fanout::run(READ_CONCURRENCY, &wanted, |index| {
            oss_reader::read_descriptor(&self.store, &self.base, index)
        });
        for (index, outcome) in wanted.iter().zip(read) {
            if let Ok(Some((bytes, meta))) = outcome {
                reads.keep_descriptor(index, bytes, meta);
                planned.push(index);
            }
        }
        let mut kept = self.kept();
        for index in planned {
            if let (Some(bytes), Some(meta)) = (reads.descriptor(index), reads.meta(index)) {
                kept.keep_index(index, bytes, meta, now);
            }
        }
        from_kept
    }

    /// Reads again the descriptor of each of `indexes`, judged from what was
    /// kept, that has a shard of `members` not skipped: a kept descriptor
    /// judges, never opens. Same bytes keep the registers read under it;
    /// other bytes replace it and drop them, so the open reads its register
    /// under the new one; a failed read leaves the open to read both.
    fn refresh_opened(
        &self,
        members: &[(&str, u32)],
        skip: &mut [bool],
        indexes: &[&str],
        reads: &mut PlanReads,
    ) {
        // ALLOC: one name an index, at most the search's index cap.
        let opened: Vec<&str> = indexes
            .iter()
            .copied()
            .filter(|index| {
                members
                    .iter()
                    .zip(skip.iter())
                    .any(|((name, shard), skipped)| {
                        name == index
                            && !skipped
                            && self.lock().peek(&set_key(name, *shard)).is_none()
                    })
            })
            .collect();
        // The rest open nothing they know of: their read-ahead goes, so a
        // shard evicted before the fan-out reaches it reads a fresh one.
        for index in indexes {
            if !opened.contains(index) {
                reads.forget_descriptor(index);
            }
        }
        let read = fanout::run(READ_CONCURRENCY, &opened, |index| {
            oss_reader::read_descriptor(&self.store, &self.base, index)
        });
        let now = Instant::now();
        for (index, outcome) in opened.iter().zip(read) {
            let same = match (&outcome, reads.descriptor(index)) {
                (Ok(Some((bytes, _))), Some(kept)) => bytes.as_slice() == kept,
                _ => false,
            };
            if same {
                continue;
            }
            reads.forget_descriptor(index);
            // Changed or unread: what was judged on the kept one is searched.
            for ((name, _), skipped) in members.iter().zip(skip.iter_mut()) {
                if name == index {
                    *skipped = false;
                }
            }
            if let Ok(Some((bytes, meta))) = outcome {
                let meta = Arc::new(meta);
                self.kept().keep_index(index, &bytes, &meta, now);
                reads.keep_descriptor(index, bytes, meta);
            }
        }
    }

    /// The shards of `members` to judge: not open here, of an index whose
    /// descriptor was read and that pins no analyzer.
    fn cold<'r>(&self, members: &[(&'r str, u32)], reads: &'r PlanReads) -> Vec<Judged<'r>> {
        // ALLOC: one entry a cold shard, at most the search's shard cap.
        let mut judged = Vec::new();
        for (at, (index, shard)) in members.iter().enumerate() {
            let (Some(descriptor), Some(meta)) = (reads.descriptor(index), reads.meta(index))
            else {
                continue;
            };
            let pins = oss_reader::pin_settings::pins_of(&meta.settings);
            if !pins.is_ok_and(|p| p.is_empty()) {
                continue;
            }
            if self.lock().peek(&set_key(index, *shard)).is_some() {
                continue;
            }
            judged.push(Judged {
                at,
                shard: *shard,
                descriptor,
            });
        }
        judged
    }
}
