//! What a drain runs over and reports: the seams to the held shards, this
//! node's confirmations, the held shards' indices and the holdings record,
//! and the drain's status.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use oss_cluster::pins::CommitKey;
use oss_transport::actions::copy_confirm::CopyFile;

/// The shards this node holds, and letting one go.
pub trait Held: Send + Sync {
    /// Each held shard (`<uuid>/<n>`) with its index name when known.
    fn held_shards(&self) -> Vec<(String, Option<Arc<str>>)>;
    /// The sets `shard` keeps at `generation` or above, in generation
    /// order, each with its extents sorted.
    fn sets_from(&self, shard: &str, generation: u64) -> Vec<(CommitKey, Arc<[CopyFile]>)>;
    /// The keys of `shard`'s claim sets (docs/specs/metadata-on-state
    /// AC-51), handed on as claims.
    fn claims(&self, _shard: &str) -> Vec<CommitKey> {
        // ALLOC: none: an empty list.
        Vec::new()
    }
    /// Gives up every pin of `shard`.
    fn release_held(&self, shard: &str);
}

impl Held for crate::local_copy::LocalCopies {
    fn held_shards(&self) -> Vec<(String, Option<Arc<str>>)> {
        Self::held_shards(self)
    }

    fn sets_from(&self, shard: &str, generation: u64) -> Vec<(CommitKey, Arc<[CopyFile]>)> {
        Self::sets_from(self, shard, generation)
    }

    fn claims(&self, shard: &str) -> Vec<CommitKey> {
        Self::claims(self, shard)
    }

    fn release_held(&self, shard: &str) {
        Self::release_held(self, shard);
    }
}

/// Whether this node's confirmations have gone quiet.
///
/// Sound only if the node refuses every confirm request (`Draining`)
/// before the drain starts, and a request counts as in flight from before
/// it reads the draining flag until its answer: else one that read the
/// flag clear could pin and confirm after the barrier passed.
pub trait Quiet: Send + Sync {
    /// `None` while a confirm request is in flight on this node; else how
    /// long since its last `Confirmed` answer (`Duration::MAX` if none).
    fn quiet_for(&self) -> Option<Duration>;
}

/// Why a held shard is not let go yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Waiting {
    /// Too few holders confirmed: the fleet cannot meet the rule now.
    Fleet,
    /// A bucket member: not evacuated yet.
    Bucket,
    /// The pin log knows no index name for it.
    UnknownIndex,
    /// The index restores or is read-blocked.
    Restoring,
    /// A read failed; asked again at the next walk.
    Error,
    /// Its register moved under every ask of this walk.
    Moving,
    /// A holder keeps a newer generation than the register names: a
    /// commit that may still publish; asked again at the next walk.
    Stale,
    /// A confirmation of this node's came after the barrier: released only
    /// once they are quiet again.
    Confirming,
    /// This node still writes the shard of an index on node disks: its own
    /// sets stay until the shard is handed to another writer.
    Writer,
    /// Nothing held, but another writer's quorum log epoch this node keeps
    /// a replica of is still open (docs/specs/ebs-drain-quorum): counted
    /// by epoch, not by shard.
    Quorum,
}

impl Waiting {
    /// The reason's name in the drain status.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fleet => "fleet",
            Self::Bucket => "bucket",
            Self::UnknownIndex => "unknown_index",
            Self::Restoring => "restoring",
            Self::Error => "error",
            Self::Moving => "moving",
            Self::Stale => "stale",
            Self::Confirming => "confirming",
            Self::Writer => "writer",
            Self::Quorum => "quorum",
        }
    }
}

/// What a held shard's index says of it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    /// The index is gone, is another index (uuid), lacks the shard, or its
    /// register is absent while the descriptor names it: let it go.
    Gone,
    /// Not decided now.
    Wait(Waiting),
    /// The commit its register names: the manifest's term, the register's
    /// generation, and the commit's extents sorted.
    Commit {
        /// The manifest's term.
        term: u64,
        /// The register's current generation.
        generation: u64,
        /// The commit's extents.
        files: Arc<[CopyFile]>,
        /// For an index on node disks, the nodes its manifest names as
        /// holding the commit: its confirmed holders, then its writer
        /// (ADR 0907); `None` for an index in the object store.
        on_disks: Option<Arc<[String]>>,
    },
}

/// Reads a held shard's index: its descriptor (checked against `uuid`)
/// and commit register.
pub trait Commits: Send + Sync {
    /// What shard `shard` of index `index` (uuid `uuid`) is now.
    fn look(&self, index: &str, uuid: &str, shard: u32) -> Look;
}

/// The holdings record, brought to what is still held.
pub trait Record: Send + Sync {
    /// Removes `released` (every shard this drain let go) from the record
    /// once nothing is held; false when it should be tried again.
    fn reconcile(&self, released: &[String]) -> bool;
}

/// The quorum log epochs this node keeps for other writers
/// (docs/specs/ebs-drain-quorum).
pub trait QuorumHeld: Send + Sync {
    /// From now on, no writer opens or rolls an epoch onto this node.
    fn leave(&self);
    /// How many epochs of other writers held here their registers still
    /// list open with this node among the replicas; a register that
    /// cannot be read counts every epoch held of its writer.
    fn open_foreign(&self) -> usize;
}

/// Where a drain stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not started.
    #[default]
    Idle,
    /// Waiting for confirmations to go quiet.
    Barrier,
    /// Walking the held shards.
    Evacuating,
    /// Nothing held; the holdings record is being reconciled.
    Reconciling,
    /// Nothing held and the record reconciled.
    Drained,
    /// Stopped before the end (the node shuts down).
    Stopped,
}

/// The drain's progress, for its status route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrainStatus {
    /// Where it stands.
    pub phase: Phase,
    /// Shards held at the last walk.
    pub held: usize,
    /// Shards let go after enough copies, or because they are gone.
    pub released: u64,
    /// Shards waiting at the last walk, by reason.
    pub waiting: BTreeMap<Waiting, usize>,
    /// When the drain started, in epoch milliseconds.
    pub started_at: i64,
    /// When a shard was last let go, in epoch milliseconds (0: never).
    pub last_progress_at: i64,
}

impl Phase {
    /// The phase's name in the drain status.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Barrier => "barrier",
            Self::Evacuating => "evacuating",
            Self::Reconciling => "reconciling",
            Self::Drained => "drained",
            Self::Stopped => "stopped",
        }
    }
}

impl DrainStatus {
    /// The status as the drain routes answer it: `drained` is true only
    /// once nothing is held, the record is reconciled and `settled` (the
    /// node's lease no longer says `search`).
    #[must_use]
    pub fn to_json(&self, settled: bool) -> String {
        use std::fmt::Write as _;
        // ALLOC: one status body, a few hundred bytes, once a status request.
        let mut out = format!(
            r#"{{"drained":{},"evacuates":true,"phase":"{}","held":{},"released":{},"waiting":{{"#,
            self.phase == Phase::Drained && settled,
            self.phase.as_str(),
            self.held,
            self.released,
        );
        for (n, (reason, count)) in self.waiting.iter().enumerate() {
            let comma = if n == 0 { "" } else { "," };
            let _ = write!(out, r#"{comma}"{}":{count}"#, reason.as_str());
        }
        let _ = write!(
            out,
            r#"}},"started_at":{},"last_progress_at":{}}}"#,
            self.started_at, self.last_progress_at
        );
        out
    }
}
