//! What the writer role tells the tail overlay as shards are written,
//! published and let go.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_format::WalRecord;

use super::WriterRole;

/// Takes the events the tail overlay keeps and pushes records for. Called
/// outside any shard lock except `acked`, which runs after the log has the
/// records.
pub trait TailSink: Send + Sync {
    /// `records` of the shard were acknowledged.
    fn acked(&self, index: &str, uuid: &str, shard: u32, records: &[WalRecord<'static>]);
    /// A commit holding every operation through `checkpoint` was published.
    fn published(&self, uuid: &str, shard: u32, checkpoint: i64);
    /// The node no longer writes the shard.
    fn released(&self, uuid: &str, shard: u32);
    /// Waits, bounded, until the nodes that search the shard hold every
    /// record acknowledged for it, and with `grants` until the grants this
    /// node cannot reach have run out. True when the shard's writes are
    /// visible to those searches, so a refresh need not publish a commit;
    /// false when they are not (the default: nothing is waited for).
    fn await_visible(&self, _uuid: &str, _shard: u32, _grants: bool) -> bool {
        false
    }
    /// A refresh that had something to make visible was answered from the
    /// tail (`from_tail`), or fell back to a publish: counted before the
    /// publish, whether it then applies, stages or fails.
    fn refreshed(&self, _from_tail: bool) {}
    /// The shards the sink keeps so much of that it would soon drop
    /// records, each with what a commit must hold to bring it back under:
    /// none for a sink that keeps nothing.
    fn pressed(&self) -> Vec<crate::tail_keep::Pressed> {
        Vec::new()
    }
    /// Whether the sink still keeps a record of the shard at or below
    /// `through`: false for a sink that keeps nothing.
    fn holds_through(&self, _uuid: &str, _shard: u32, _through: i64) -> bool {
        false
    }
    /// A pressed shard had its register written: by its staged commit
    /// (`flushed`) or by a full publish.
    fn relieved(&self, _flushed: bool) {}
    /// The node's `serverless_tail` stats section, as JSON: `None` for a
    /// sink that keeps nothing.
    fn stats_json(&self) -> Option<String> {
        None
    }
}

/// Takes the commits publishes stage, to tell the readers of the shard.
/// Called outside any lock of the role; it must not wait on a send.
pub trait CommitSink: Send + Sync {
    /// A publish of shard `shard` of `index` (with `uuid`) produced the
    /// commit `manifest`, the register value it wrote.
    ///
    /// `taken_over`: the publish is the first of a node that has just taken
    /// the shard over, so the readers hold a dead writer's commit and tail.
    fn published(&self, index: &str, uuid: &str, shard: u32, manifest: &[u8], taken_over: bool);

    /// The readers the sink pushes shard `shard` of `index` to beyond the
    /// ones placement ranks: those that said they have it open. A sink
    /// that keeps none answers none.
    fn open_readers(&self, _index: &str, _shard: u32) -> Vec<String> {
        Vec::new()
    }

    /// Counts `reader` as having shard `shard` of `index` open, so its next
    /// commits are pushed to it. A sink that keeps none ignores it.
    fn holds(&self, _index: &str, _shard: u32, _reader: &str) {}

    /// This node learned that `holder` holds shard `shard` of `index` (with
    /// `uuid`), which write routing sends here: a sink that keeps readers
    /// names them to the holder. One that keeps none ignores it.
    fn held_elsewhere(&self, _index: &str, _uuid: &str, _shard: u32, _holder: &str) {}
}

/// How far a refreshing write is made visible before it is answered (the
/// shell's `RefreshVisibility`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RefreshVisibility {
    /// The writer's own refresh and a published commit: no wait.
    #[default]
    Owner,
    /// Wait for the search nodes the shard is pushed to.
    Serving,
    /// As `Serving`, and every search node asks the writer for a grant
    /// before it answers.
    Everywhere,
}

impl RefreshVisibility {
    /// The mode named `word`: `owner`, `serving` or `everywhere`.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "owner" => Some(Self::Owner),
            "serving" => Some(Self::Serving),
            "everywhere" => Some(Self::Everywhere),
            _ => None,
        }
    }

    /// Whether a refresh waits for search nodes at all.
    pub fn waits(self) -> bool {
        self != Self::Owner
    }

    /// Whether search nodes answer only under a grant from the writer.
    pub fn grants(self) -> bool {
        self == Self::Everywhere
    }

    fn code(self) -> u8 {
        match self {
            Self::Owner => 0,
            Self::Serving => 1,
            Self::Everywhere => 2,
        }
    }

    pub(super) fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Serving,
            2 => Self::Everywhere,
            _ => Self::Owner,
        }
    }

    pub(super) fn to_code(self) -> u8 {
        self.code()
    }
}

impl WriterRole {
    /// Sends what is acknowledged, published and released to `sink`. False,
    /// and nothing changed, when a sink is set already.
    pub fn set_tail_sink(&self, sink: Arc<dyn TailSink>) -> bool {
        self.tail.set(sink).is_ok()
    }

    /// Tells `sink` of every commit a publish stages. False, and nothing
    /// changed, when a sink is set already.
    pub fn set_commit_sink(&self, sink: Arc<dyn CommitSink>) -> bool {
        self.commits.set(sink).is_ok()
    }

    /// The readers the commit sink counts as having shard `shard` of
    /// `index` open; none without a sink.
    pub(crate) fn open_readers(&self, index: &str, shard: u32) -> Vec<String> {
        self.commits
            .get()
            .map(|sink| sink.open_readers(index, shard))
            .unwrap_or_default()
    }

    /// Counts each of `readers` as having shard `shard` of `index` open in
    /// the commit sink, so the commits this node publishes of it reach them:
    /// the readers a shard handed to this node had open at its old holder.
    pub fn note_readers<'a>(
        &self,
        index: &str,
        shard: u32,
        readers: impl IntoIterator<Item = &'a str>,
    ) {
        if let Some(sink) = self.commits.get() {
            for reader in readers {
                sink.holds(index, shard, reader);
            }
        }
    }

    /// How far a refresh is made visible before it returns. `owner`, the
    /// default, publishes a commit; the others wait for the search nodes
    /// instead, and publish only when the wait does not reach them.
    pub fn set_refresh_visibility(&self, visibility: RefreshVisibility) {
        self.visibility
            .store(visibility.to_code(), Ordering::Relaxed);
    }

    /// The mode a refresh is in.
    pub fn refresh_visibility(&self) -> RefreshVisibility {
        RefreshVisibility::from_code(self.visibility.load(Ordering::Relaxed))
    }
}
