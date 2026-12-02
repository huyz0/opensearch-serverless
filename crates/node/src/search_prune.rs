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

use lucene_analysis::Analyzer;
use oss_blob::BlobStore;
use oss_coordinator::fanout::{self, TaskError};
use oss_reader::dsl::SearchSource;
use oss_types::settings::{BoolSetting, Scope, Setting};

use super::SearchService;
use super::open_shard::set_key;
use super::plan::PlanReads;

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

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[PRUNE_ENABLED.setting()];

/// The most registers or heads a judgement reads at a time.
const READ_CONCURRENCY: usize = 16;

/// A cold shard being judged: where it is in the search, and what it needs.
struct Judged<'a> {
    at: usize,
    shard: u32,
    descriptor: &'a [u8],
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Whether searches skip the shards their query rules out, by the
    /// setting: the cluster register's, else the node's, else off.
    pub fn prune_enabled(&self) -> bool {
        self.node_bool(&PRUNE_ENABLED)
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
        self.read_cold_descriptors(members, reads);
        let registers = self.read_registers(members, reads);
        if registers.is_empty() {
            return skip;
        }
        let analyzer = Analyzer::standard(None);
        // ALLOC: one entry a cold shard the digest rules out.
        let mut excluded: Vec<(usize, u64)> = Vec::new();
        for (at, register) in registers {
            let Some(&(index, shard)) = members.get(at) else {
                continue;
            };
            // A bucket member, or a register that failed to read: searched.
            let Some(register) = register else { continue };
            if let Some(bytes) = &register {
                let ruled_out = oss_reader::committed(bytes).ok().and_then(|c| {
                    let meta = reads.meta(index)?;
                    let digest = c.digest.as_ref()?;
                    oss_reader::prune_judge::excludes(
                        source.query.as_ref(),
                        &meta.mapping,
                        &analyzer,
                        source.now_millis,
                        digest,
                    )
                    .then_some(c.term)
                });
                if let Some(term) = ruled_out {
                    excluded.push((at, term));
                }
            }
            reads.keep_register(index, shard, register);
        }
        if excluded.is_empty() {
            return skip;
        }
        let heads = fanout::run(READ_CONCURRENCY, &excluded, |(at, _)| {
            let Some((index, shard)) = members.get(*at) else {
                return Ok(None);
            };
            match reads.descriptor(index) {
                Some(descriptor) => {
                    oss_reader::read_shard_head(&self.store, &self.base, descriptor, *shard)
                }
                None => Ok(None),
            }
        });
        for ((at, term), head) in excluded.iter().zip(heads) {
            let Some((index, _)) = members.get(*at) else {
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
                        && u64::try_from(head.term).is_ok_and(|t| t == *term)
                }
                Ok(None) | Err(TaskError::Failed(_) | TaskError::Panicked) => false,
            };
            if let Some(slot) = skip.get_mut(*at) {
                *slot = quiet;
            }
        }
        if skip.iter().all(|s| *s)
            && let Some(first) = skip.first_mut()
        {
            *first = false;
        }
        skip
    }

    /// Reads the commit register of each shard of `members` to judge, every
    /// one at once: by its place in `members`, `None` for one of a bucket
    /// or one that failed to read (searched), else the register, `None`
    /// when absent.
    fn read_registers(
        &self,
        members: &[(&str, u32)],
        reads: &PlanReads,
    ) -> Vec<(usize, Option<Option<Vec<u8>>>)> {
        let judged = self.cold(members, reads);
        let read = fanout::run(
            READ_CONCURRENCY,
            &judged,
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

    /// Reads the descriptor of each index of `members` that has a shard not
    /// open here and whose descriptor the plan did not read (its shape was
    /// kept), every one at once. One that fails is left unread, and its
    /// shards are searched.
    fn read_cold_descriptors(&self, members: &[(&str, u32)], reads: &mut PlanReads) {
        // ALLOC: one name an index to read, at most the search's index cap.
        let mut wanted: Vec<&str> = Vec::new();
        for (index, shard) in members {
            if reads.meta(index).is_some() || wanted.contains(index) {
                continue;
            }
            if self.lock().peek(&set_key(index, *shard)).is_none() {
                wanted.push(index);
            }
        }
        let read = fanout::run(READ_CONCURRENCY, &wanted, |index| {
            oss_reader::read_descriptor(&self.store, &self.base, index)
        });
        for (index, outcome) in wanted.iter().zip(read) {
            if let Ok(Some((bytes, meta))) = outcome {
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
