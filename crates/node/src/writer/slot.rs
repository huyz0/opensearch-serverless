//! One shard held by this node: its in-memory directory and the engine
//! over it, owned together so the slot can live in a map.

use oss_writer::index::Digested;
use oss_writer::index::ReplayWal;
use std::collections::VecDeque;
use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_format::{ShardHead, ShardKey};
use oss_writer::bulk::Kind;
use oss_writer::index::{Expect, Fetched, Refused, Shard, Written};

use oss_writer::mapping::Mapping;
use oss_writer::publish::ShardPublisher;
use oss_writer::takeover::{Adopted, LogClass, ShardEngine, adopt_from};

use super::Takeover;
use super::pipeline::Pipeline;
use super::snapshot::Snapshot;

self_cell::self_cell!(
    /// The directory and the shard that borrows it.
    struct Cell {
        owner: ByteBuffersDirectory,
        #[not_covariant]
        dependent: Shard,
    }
);

/// A shard this node writes, at the term it was opened under.
pub(super) struct ShardSlot {
    cell: Cell,
    key: ShardKey,
    term: i64,
    released: bool,
    /// Handed back to the node placement now names: every later write to
    /// it goes there instead.
    moved_to: Option<String>,
    /// Closed by hibernation: the engine's memory is freed and every write
    /// it took is in a published commit.
    asleep: bool,
    /// When a write or a read last reached the shard, in milliseconds.
    used_at: u64,
    /// The groups staged and not yet acknowledged.
    pipeline: Arc<Pipeline>,
    /// The first sequence number of each such group, oldest first.
    unacked: VecDeque<i64>,
    /// Whether its index is in the `ebs` storage mode: its writes go to the
    /// quorum log. Final, as the mode is.
    ebs: bool,
    /// What its directory is charged to the `writer_shards` pool, from its
    /// open until the slot is dropped (ADR 0219); none on a role that
    /// charges nothing.
    charge: Option<super::memory::Charge>,
    /// Sealed for a move to another serverless cluster: it takes no write.
    sealed: bool,
}

/// The analyzers a shard is opened with: its pins' modules, the models its
/// mapping names and the analyzers its index defines.
pub(super) type Analyzers<'a> = (
    Option<&'a dyn super::takeover::PinnedModules>,
    Option<Arc<dyn oss_doc::lucene::ModelLookup>>,
    Option<Arc<oss_doc::lucene::custom::Registry>>,
);

impl ShardSlot {
    pub(super) fn set_native_flush(
        &mut self,
        gate: Arc<dyn oss_writer::index::FlushGate>,
    ) -> Result<(), String> {
        self.cell
            .with_dependent_mut(|_, shard| shard.set_native_flush(gate))
    }

    /// Opens a shard of `key` under `term`, its documents read against
    /// `mapping`, over the files `fill` puts in its directory first: none
    /// for an empty shard, a commit's for a shard taken over. A stored
    /// percolator query over a field the mapping lacks is refused, or read
    /// as text when `unmapped_as_text`. New segments use `codec`.
    pub(super) fn open(
        key: ShardKey,
        term: i64,
        (mapping, unmapped_as_text, format, gc_deletes, context_aware): (
            Arc<Mapping>,
            bool,
            oss_writer::index::knn::WriterFormat,
            Option<u64>,
            Option<usize>,
        ),
        (modules, models, analysis): Analyzers<'_>,
        clock: fn() -> u64,
        merging: Option<(
            oss_writer::index::MergeSource,
            Arc<dyn oss_writer::index::MergeGate>,
        )>,
        fill: impl FnOnce(&ByteBuffersDirectory) -> Result<(), String>,
    ) -> Result<Self, String> {
        #[cfg(not(feature = "reader"))]
        let _ = unmapped_as_text;
        let owner = ByteBuffersDirectory::new();
        fill(&owner)?;
        let cell = Cell::try_new(owner, |dir| {
            let (w, derived) =
                oss_writer::index::knn::open_writer_with_format(dir, &mapping, format)?;
            let grouping = mapping.context_aware_grouping().map(str::to_owned);
            let script = mapping.context_aware_grouping_script().map(str::to_owned);
            Shard::new(dir, w, mapping, term, Box::new(clock)).map(|s| {
                let mut s = s.with_derived_source(derived).with_gc_deletes(gc_deletes);
                if let Some(max) = context_aware {
                    s = s.with_context_aware(grouping.as_deref(), max);
                    if let Some(script) = &script {
                        s = s.with_grouping_script(Arc::new(
                            super::opener::grouping_script::PainlessGrouping::new(script),
                        ));
                    }
                }
                if !format.index_knn {
                    s = s.with_exact_knn();
                }
                if let Some(models) = models {
                    s = s.with_models(models);
                }
                // A stored percolator query is checked by the reader's parser;
                // a build without it refuses one.
                #[cfg(feature = "reader")]
                {
                    s = s.with_percolator(Arc::new(
                        super::percolator_check::QueryCheck::mapping_unmapped_as_text(
                            unmapped_as_text,
                        )
                        .with_analysis(analysis.clone()),
                    ));
                }
                if let Some((source, gate)) = merging {
                    s = s.with_merging_from(source, gate);
                }
                if let Some(analysis) = analysis {
                    s = s.with_analysis(analysis);
                }
                // A pinned field is indexed by its module, never by the
                // built-in analyzer.
                for (name, analyzer) in modules.map(|m| m.analyzers()).unwrap_or_default() {
                    s = s.with_module(&name, analyzer);
                }
                s
            })
        })?;
        Ok(Self {
            cell,
            key,
            term,
            released: false,
            moved_to: None,
            asleep: false,
            used_at: super::now_millis(),
            pipeline: Arc::default(),
            unacked: VecDeque::new(),
            ebs: false,
            charge: None,
            sealed: false,
        })
    }

    /// The shard's identity in the node log.
    pub(super) fn key(&self) -> &ShardKey {
        &self.key
    }

    /// Marks the shard's index as in the `ebs` storage mode, before any
    /// write reaches it.
    pub(super) fn set_ebs(&mut self) {
        self.ebs = true;
    }

    /// Whether its index is in the `ebs` storage mode.
    pub(super) fn ebs(&self) -> bool {
        self.ebs
    }

    /// The primary term the shard was opened under.
    pub(super) fn term(&self) -> i64 {
        self.term
    }

    /// Marks the slot released: its engine holds writes the log does not,
    /// so every later write to it is refused.
    pub(super) fn release(&mut self) {
        self.released = true;
    }

    /// Whether the shard is sealed for a move: its head says so.
    pub(super) fn sealed(&self) -> bool {
        self.sealed
    }

    /// Marks the shard sealed, or not, as its head was just written.
    pub(super) fn set_sealed(&mut self, sealed: bool) {
        self.sealed = sealed;
    }

    /// Marks the slot released because its head was given back for `node`
    /// to take: a write that finds it so goes there.
    pub(super) fn move_to(&mut self, node: String) {
        self.released = true;
        self.moved_to = Some(node);
    }

    /// The node the slot was handed back for, if it was.
    pub(super) fn moved_to(&self) -> Option<&str> {
        self.moved_to.as_deref()
    }

    /// Whether the slot was released.
    pub(super) fn released(&self) -> bool {
        self.released
    }

    /// Whether the slot was put to sleep.
    pub(super) fn asleep(&self) -> bool {
        self.asleep
    }

    /// Marks the slot asleep: a write that finds it so wakes the shard.
    pub(super) fn sleep(&mut self) {
        self.asleep = true;
    }

    /// When a write or a read last reached the shard.
    pub(super) fn used_at(&self) -> u64 {
        self.used_at
    }

    /// Applies one write to the engine.
    pub(super) fn apply(
        &mut self,
        kind: Kind,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
        create: bool,
        expect: &Expect,
    ) -> Result<Written, Refused> {
        self.used_at = super::now_millis();
        self.cell.with_dependent_mut(|_, shard| match kind {
            Kind::Delete => shard.delete(id, expect),
            _ => shard.index_routed(id, source, routing, create, expect),
        })
    }

    /// Takes a document's mapping update only once `gate` holds it.
    pub(super) fn set_growth_gate(&mut self, gate: oss_writer::index::GrowthGate) {
        self.cell
            .with_dependent_mut(|_, shard| shard.set_growth_gate(gate));
    }

    /// Starts a group: a write the gate refused stopped only the last one.
    pub(super) fn begin_group(&mut self) {
        self.cell.with_dependent_mut(|_, shard| shard.begin_group());
    }

    /// What the writes applied since the last call added to the shard's
    /// mapping, for the descriptor to hold.
    pub(super) fn take_growth(&mut self) -> Option<Mapping> {
        self.cell.with_dependent_mut(|_, shard| shard.take_growth())
    }

    /// The highest sequence number the engine assigned, negative for none.
    pub(super) fn max_seq_no(&self) -> i64 {
        // QUIESCED: the raw engine mark; callers hold a quiesce or take `acked_seq_no`.
        self.cell.with_dependent(|_, shard| shard.max_seq_no())
    }

    /// The live documents of the shard, when it counts them.
    pub(super) fn live_docs(&self) -> Option<u64> {
        self.cell.with_dependent(|_, shard| shard.live_docs())
    }

    /// Whether a staged group of the shard failed, so the slot is to be released.
    pub(super) fn failed(&self) -> bool {
        self.pipeline.failed()
    }

    /// The shard's pipeline of staged groups.
    pub(super) fn pipeline(&self) -> Arc<Pipeline> {
        Arc::clone(&self.pipeline)
    }

    /// Notes a staged group whose first sequence number is `first`.
    pub(super) fn stage(&mut self, first: i64) {
        self.unacked.push_back(first);
    }

    /// Notes the oldest staged group acknowledged.
    pub(super) fn acknowledge(&mut self) {
        self.unacked.pop_front();
    }

    /// The highest sequence number whose write is in the log: the engine's
    /// when no group is staged, else one below the oldest staged group's
    /// first.
    pub(super) fn acked_seq_no(&self) -> i64 {
        match self.unacked.front() {
            Some(first) => first.saturating_sub(1),
            // ACKED: nothing is staged, so the engine's mark is the acknowledged one.
            None => self.max_seq_no(),
        }
    }

    /// Counts the shard's writes so far with `count`, or its live root
    /// documents without one, after a refresh that commits to the slot's
    /// own directory and publishes nothing.
    pub(in crate::writer) fn count_now(
        &mut self,
        count: Option<&super::migrate::count::MatchCounter<'_>>,
    ) -> Result<u64, String> {
        let counted = self.cell.with_dependent_mut(|_, shard| match count {
            Some(count) => shard.count_with(count),
            None => shard.refreshed_live_docs(),
        });
        self.recharge();
        counted
    }

    /// At most `max` live root documents after `after` in `_id` order,
    /// read after a refresh that publishes nothing.
    pub(in crate::writer) fn ids_now(
        &mut self,
        after: Option<&[u8]>,
        max: usize,
    ) -> Result<Vec<oss_writer::index::LiveId>, String> {
        let page = self.cell.with_dependent_mut(|_, shard| {
            shard.refreshed_with(|reader| {
                reader.map_or_else(
                    || Ok(Vec::new()),
                    |r| oss_writer::index::live_ids_after(r, after, max),
                )
            })
        });
        self.recharge();
        page
    }

    /// Commits the engine and takes the files of that commit, with the term
    /// to publish them under, the commit's pruning digest and its live
    /// document count, so the upload
    /// can go on without this slot.
    pub(super) fn snapshot(
        &mut self,
    ) -> Result<
        (
            Snapshot,
            u64,
            Option<oss_format::PruningDigest>,
            Option<u64>,
        ),
        String,
    > {
        let term = u64::try_from(self.term).map_err(|e| e.to_string())?;
        let taken = self.cell.with_dependent_mut(|dir, shard| {
            shard.refresh()?;
            let files = shard.committed_files()?;
            Ok((
                Snapshot::of(dir, &files)?,
                term,
                shard.pruning_digest(),
                shard.live_docs(),
            ))
        });
        self.recharge();
        taken
    }

    /// The live document of `id`; see [`Shard::get`].
    pub(super) fn get(&mut self, id: &str, realtime: bool) -> Result<Option<Fetched>, String> {
        self.used_at = super::now_millis();
        self.cell
            .with_dependent_mut(|_, shard| shard.get(id, realtime))
    }

    /// Claims the shard's register for `writer` before its first publish
    /// ([`ShardPublisher::claim`]): an `ebs` shard only, whose holders keep
    /// its commits; any other's take swaps nothing more.
    pub(super) fn claim(
        &mut self,
        publisher: &mut ShardPublisher,
        writer: &str,
    ) -> Result<Option<u64>, String> {
        if !self.ebs() {
            return Ok(None);
        }
        let term = u64::try_from(self.term).map_err(|e| e.to_string())?;
        self.cell
            .with_dependent_mut(|dir, _| publisher.claim(dir, term, writer))
            .map_err(|e| e.to_string())
    }

    /// Brings the shard to a published commit under the head `won`: replays
    /// what the head's writers logged and did not publish, publishes it
    /// through `publisher`, and clears those writers from the head.
    pub(super) fn adopt(
        &mut self,
        publisher: &mut ShardPublisher,
        writer: &str,
        now_millis: u64,
        takeover: &Takeover,
        won: &ShardHead,
    ) -> Result<Adopted, String> {
        let key = self.key.clone();
        // An `ebs` shard's writers logged to their quorum logs, any other's
        // to their S3 logs (docs/specs/ebs-quorum-takeover D8).
        let class = if self.ebs() {
            LogClass::Quorum
        } else {
            LogClass::S3
        };
        self.cell.with_dependent_mut(|dir, shard| {
            let mut engine = ShardEngine::new(shard, dir, publisher, writer, now_millis);
            adopt_from(
                &key,
                won,
                &takeover.predecessors,
                class,
                &mut engine,
                &takeover.heads,
                takeover.max_buffer_bytes,
            )
            .map_err(|e| e.to_string())
        })
    }

    /// Applies a record another shard logged with the sequence identity it
    /// carries, as a takeover replays one: a split's tail into a half.
    /// Whether it changed the shard.
    pub(super) fn replay(&mut self, record: &oss_format::WalRecord<'_>) -> Result<bool, String> {
        self.cell
            .with_dependent_mut(|_, shard| shard.replay(record).map_err(|e| format!("{e:?}")))
    }

    /// Refreshes the engine so its writes are visible to its own reads;
    /// whether it wrote a commit (new writes, or a merge).
    pub(super) fn refresh(&mut self) -> Result<bool, String> {
        let wrote = self.cell.with_dependent_mut(|_, shard| {
            let before = shard.commit_generation();
            shard.refresh()?;
            Ok::<bool, String>(shard.commit_generation() != before)
        });
        self.recharge();
        wrote
    }

    /// Charges the slot for what its directory holds now (ADR 0219).
    pub(super) fn set_charge(&mut self, charge: Option<super::memory::Charge>) {
        self.charge = charge;
        self.recharge();
    }

    /// Charges what an open's own replay flushed or merged (ADR 0219).
    pub(super) fn recharge_after_open(&mut self) {
        self.recharge();
    }

    /// Sets the charge to what the directory holds after a flush or merge.
    fn recharge(&mut self) {
        if let Some(charge) = &mut self.charge {
            charge.recharge(self.cell.borrow_owner());
        }
    }

    /// Whether the tail indexer can serve the shard's mapped vectors.
    /// Graph fields still require a published commit.
    pub(super) fn tail_searchable(&self) -> bool {
        fn leaf_has_graph(leaf: &oss_writer::mapping::Leaf, index_knn: bool) -> bool {
            (leaf.ty() == oss_writer::mapping::FieldType::Knn
                && !leaf.uses_exact_knn_values(index_knn))
                || leaf
                    .multi_fields()
                    .iter()
                    .any(|(_, sub)| leaf_has_graph(sub, index_knn))
        }
        fn has_graph(object: &oss_writer::mapping::Object, index_knn: bool) -> bool {
            object.children().iter().any(|(_, mapper)| match mapper {
                oss_writer::mapping::Mapper::Object(child) => has_graph(child, index_knn),
                oss_writer::mapping::Mapper::Leaf(leaf) => leaf_has_graph(leaf, index_knn),
            })
        }
        self.cell
            .with_dependent(|_, shard| !has_graph(shard.mapping().root(), shard.index_knn()))
    }
}
