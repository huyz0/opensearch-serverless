//! Copying a stock snapshot's shard into the bucket before its primary
//! opens (`docs/specs/stock-switch`, slice 2): a stock cluster restores a
//! snapshot into a `hybrid` index, and the member the manager places the
//! primary on copies the shard's files from the repository, lands the
//! shard's manifest, and only then opens the copy and reports it started.
//!
//! The copy runs on a worker thread of its own, never on the data plane's:
//! [`Engine::prepare`] answers [`Prepared::Pending`] while it runs, and the
//! data plane plans the copy again a second later. Only an initializing
//! primary whose recovery source is a snapshot is copied; a promotion, a
//! replica and a primary of any other recovery open as before. A shard
//! whose manifest is already there is not copied again, so a member that
//! restarts mid-restore, or a second member the manager moves the primary
//! to, finishes it with one register read.
//!
//! The repository must sit under one of the node's stock repository roots
//! (`serverless.snapshots.stock.fs_roots` and `s3_roots`, node-local), as
//! a native stock restore's must.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use oss_blob::SourceRoots;
use oss_meta::{CopyBuffers, Landed, SnapshotRestorer, StockRepo, StockShardCopy, StockSource};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::customs::repositories::Repositories;
use oss_stock_cluster_state::routing::recovery::{RecoverySource, SnapshotSource};
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{SearchAsk, Searched};
use super::engine::{Engine, Prepared};
use super::plan::Assigned;
use crate::stock_s3::{RepoPlace, SourceRefused, SourceS3, open_source};

/// The most shard copies running at once: the manager starts at most four
/// primaries recovering on a node by default
/// (`cluster.routing.allocation.node_initial_primaries_recoveries`).
pub(crate) const MAX_RUNNING: usize = 4;

/// Each copy's read and write buffer.
const COPY_BYTES: usize = 1 << 20;

/// How long a finished copy's outcome is kept for a copy that is no
/// longer assigned here to ask for it.
const KEEP_DONE: Duration = Duration::from_secs(600);

/// Where this member may read a stock repository from.
pub(crate) struct Sources {
    /// The directories and buckets a repository may sit under.
    pub(crate) roots: SourceRoots,
    /// How an `s3` repository is reached, and this member's own key prefix
    /// in its bucket; none on a file-system store.
    pub(crate) s3: Option<(SourceS3, String)>,
}

/// An engine that copies a snapshot-recovering primary's files before
/// `inner` opens it.
pub(crate) struct Restoring {
    inner: Arc<dyn Engine>,
    copier: Arc<Copier>,
}

impl Restoring {
    /// `inner`, with copies landed by `restorer` from the repositories
    /// `sources` allows.
    pub(crate) fn new(
        inner: Arc<dyn Engine>,
        restorer: SnapshotRestorer,
        sources: Sources,
    ) -> Self {
        Self {
            inner,
            copier: Arc::new(Copier {
                restorer,
                sources,
                jobs: Mutex::default(),
            }),
        }
    }
}

/// One shard's copy: running, or its outcome and when it ended.
enum Job {
    Running,
    Done(Result<Landed, String>, Instant),
}

/// What a copy reads and where it lands.
struct Order {
    /// The index and shard copied into.
    shard: ShardId,
    /// The repository's type, `fs` or `s3`.
    kind: String,
    /// The repository's `location`, `bucket` and `base_path`.
    place: [String; 3],
    /// The index's id in the repository.
    index_id: String,
    /// The snapshot's uuid.
    snapshot_uuid: String,
}

struct Copier {
    restorer: SnapshotRestorer,
    sources: Sources,
    /// The copies, by index uuid and shard.
    jobs: Mutex<HashMap<(String, i32), Job>>,
}

impl Copier {
    fn jobs(&self) -> std::sync::MutexGuard<'_, HashMap<(String, i32), Job>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the copy `order` names, or answers how it went.
    fn prepare(self: &Arc<Self>, order: Order) -> Prepared {
        let key = (order.shard.index.uuid.clone(), order.shard.id); // ALLOC: one key a copy.
        let mut jobs = self.jobs();
        match jobs.get(&key) {
            Some(Job::Running) => return Prepared::Pending,
            Some(Job::Done(..)) => {
                return match jobs.remove(&key) {
                    Some(Job::Done(Ok(_), _)) => Prepared::Ready,
                    Some(Job::Done(Err(why), _)) => Prepared::Failed(why),
                    _ => Prepared::Pending,
                };
            }
            None => {}
        }
        let running = jobs.values().filter(|j| matches!(j, Job::Running)).count();
        if running >= MAX_RUNNING {
            return Prepared::Pending;
        }
        let me = Arc::clone(self);
        let started = thread::Builder::new()
            .name("stock-restore".into())
            .spawn(move || me.run(&order));
        match started {
            Ok(_) => {
                jobs.insert(key, Job::Running);
                Prepared::Pending
            }
            // Tried again when the copy is planned again.
            Err(e) => {
                oss_obs::warn!(
                    "stock restore copy not started",
                    why = e.to_string().as_str()
                );
                Prepared::Pending
            }
        }
    }

    /// Copies `order`'s shard and records how it went.
    fn run(&self, order: &Order) {
        let begun = Instant::now();
        let outcome = self.copy(order);
        let ms = u64::try_from(begun.elapsed().as_millis()).unwrap_or(u64::MAX);
        match &outcome {
            Ok(landed) => oss_obs::info!(
                "stock restore copy landed",
                index = order.shard.index.name.as_str(),
                shard = order.shard.id,
                copied = *landed == Landed::Copied,
                ms = ms
            ),
            Err(why) => oss_obs::warn!(
                "stock restore copy failed",
                index = order.shard.index.name.as_str(),
                shard = order.shard.id,
                why = why.as_str()
            ),
        }
        // ALLOC: one key a copy.
        let key = (order.shard.index.uuid.clone(), order.shard.id);
        self.jobs().insert(key, Job::Done(outcome, Instant::now()));
    }

    fn copy(&self, order: &Order) -> Result<Landed, String> {
        let [location, bucket, base_path] = &order.place;
        let place = RepoPlace {
            kind: &order.kind,
            location,
            bucket,
            base_path,
        };
        let s3 = self.sources.s3.as_ref().map(|(s3, own)| (s3, own.as_str()));
        let (store, prefix) =
            open_source(&place, &self.sources.roots, s3).map_err(|e| match e {
                SourceRefused::Unsupported(why) | SourceRefused::Bad(why) => why,
            })?;
        let shard = u32::try_from(order.shard.id).map_err(|e| e.to_string())?;
        let snapshot = StockRepo::new(&store, &prefix)
            .shard_snapshot(&order.index_id, shard, &order.snapshot_uuid)
            .map_err(|e| e.to_string())?;
        // ALLOC: two buffers a running copy, COPY_BYTES each, at most MAX_RUNNING.
        let (mut read, mut write) = (vec![0u8; COPY_BYTES], vec![0u8; COPY_BYTES]);
        self.restorer
            .land_stock_shard(
                &StockSource {
                    store: &store,
                    prefix: &prefix,
                },
                &StockShardCopy {
                    index_id: &order.index_id,
                    shard,
                    files: &snapshot.files,
                },
                (&order.shard.index.name, &order.shard.index.uuid),
                &mut CopyBuffers {
                    read: &mut read,
                    write: &mut write,
                },
            )
            .map_err(|e| e.to_string())
    }

    /// Drops outcomes no copy asked for within [`KEEP_DONE`].
    fn tidy(&self) {
        self.jobs()
            .retain(|_, job| !matches!(job, Job::Done(_, at) if at.elapsed() > KEEP_DONE));
    }
}

/// The snapshot `assigned` recovers from, when it is an initializing
/// primary the routing table shows recovering from one.
fn snapshot_of<'s>(state: &'s ClusterState, assigned: &Assigned) -> Option<&'s SnapshotSource> {
    if !assigned.copy.primary || !assigned.initializing || assigned.relocation_target {
        return None;
    }
    let shard = state
        .routing_table
        .indices
        .get(&assigned.shard.index.name)?
        .shards
        .get(&assigned.shard.id)?;
    shard.shards.iter().find_map(|copy| {
        let ours = copy
            .allocation_id
            .as_ref()
            .is_some_and(|a| a.id == assigned.copy.allocation_id);
        match &copy.recovery_source {
            Some(RecoverySource::Snapshot(source)) if ours => Some(source.as_ref()),
            _ => None,
        }
    })
}

/// What copying `source` into `assigned`'s shard reads, or why it cannot.
fn order(
    state: &ClusterState,
    assigned: &Assigned,
    source: &SnapshotSource,
) -> Result<Order, String> {
    if source.searchable || source.remote_store_shallow_copy {
        return Err(format!(
            "a hybrid copy restores only a full snapshot, and [{}] of [{}] is searchable or a remote-store shallow copy",
            source.snapshot_name, source.repository
        ));
    }
    if source.index.shard_path_type != 0 {
        return Err(format!(
            "the snapshot [{}] uses a shard layout a Rust node does not read",
            source.snapshot_name
        ));
    }
    let repository = state
        .metadata
        .customs
        .get("repositories")
        .and_then(|c| c.as_any().downcast_ref::<Repositories>())
        .and_then(|r| r.repositories.iter().find(|r| r.name == source.repository))
        .ok_or_else(|| format!("the repository [{}] is not registered", source.repository))?;
    if repository.crypto.is_some() {
        return Err(format!(
            "the repository [{}] is encrypted, which a Rust node does not read",
            source.repository
        ));
    }
    let setting = |key: &str| repository.settings.get(key).unwrap_or_default().to_owned();
    Ok(Order {
        shard: assigned.shard.clone(),
        kind: repository.kind.clone(),
        place: [setting("location"), setting("bucket"), setting("base_path")],
        index_id: source.index.id.clone(),
        snapshot_uuid: source.snapshot_uuid.clone(),
    })
}

impl Engine for Restoring {
    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        let Some(source) = snapshot_of(state, assigned) else {
            return self.inner.prepare(state, assigned);
        };
        match order(state, assigned, source) {
            Ok(order) => match self.copier.prepare(order) {
                Prepared::Ready => self.inner.prepare(state, assigned),
                other => other,
            },
            Err(why) => Prepared::Failed(why),
        }
    }

    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.inner.open(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.inner.promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.inner.close(shard);
    }

    fn tidy(&self) {
        self.copier.tidy();
        self.inner.tidy();
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.inner.writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.inner.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.inner.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.inner.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.inner.refresh(shard)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.inner.stats(shard, flags)
    }
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
