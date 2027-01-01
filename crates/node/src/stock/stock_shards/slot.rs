//! One stock shard copy this member holds: its directory on the local disk
//! and the engine over it, or the peer recovery filling it, owned together
//! so the copy can live in a map.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lucene_store::FsDirectory;
use oss_stock_cluster_state::ClusterState;
use oss_stock_engine::engine::{EngineError, LocalShard, Schema};
use oss_stock_engine::recovery::{RecoveryTarget, start_metadata, starting_seq_no};
use oss_stock_engine::translog::{FsDisk, TranslogDisk};
use oss_stock_wire::gateway::store::MetadataSnapshot;
use oss_stock_wire::shard::ShardId;

/// What a copy's directory holds open: the engine, or the recovery
/// writing into it, whose engine opens part way.
pub(crate) enum Held<'d> {
    /// The engine, open.
    Open(Box<LocalShard<'d>>),
    /// A peer recovery under way.
    Recovering(Box<RecoveryTarget<'d>>),
    /// Neither: a recovery that failed to hand over its engine.
    Gone,
}

self_cell::self_cell!(
    /// The directory and what borrows it; a segment built without the
    /// copy's lock holds the directory too.
    struct Cell {
        owner: Arc<FsDirectory>,
        #[not_covariant]
        dependent: Held,
    }
);

/// What a recovering copy tells its source: the files of its last commit
/// and the sequence number it asks operations from.
#[derive(Debug, Clone)]
pub(crate) struct Start {
    /// The last commit's files; empty for none.
    pub(crate) metadata: MetadataSnapshot,
    /// The first sequence number asked as operations, or unassigned.
    pub(crate) starting_seq_no: i64,
}

/// The largest chunk bytes a recovery holds ahead of its file's position.
const PENDING_CHUNKS: usize = 8 << 20;

/// A stock shard copy held here: a primary, or a replica recovering or
/// recovered from its primary.
pub(crate) struct Slot {
    /// The engine, until the copy is shut: a request that found the slot
    /// before then finds it empty.
    cell: Option<Cell>,
    /// The copy's allocation id, as the routing table names it.
    pub(super) allocation_id: String,
    /// The copy's directory.
    dir: PathBuf,
    /// The copy's peer recovery, for a replica: running, done or failed.
    pub(super) job: Option<super::recovery::Job>,
    /// Shut for good: let go by the data plane or by its recovery, so no
    /// recovery opens its directory again.
    released: bool,
    /// A primary's replication group.
    pub(super) group: Option<super::primary_group::Group>,
    /// The primary's operation permits.
    pub(super) permits: Arc<super::permits::Permits>,
    /// The reader and metadata a search last read.
    pub(super) view: Option<super::search::View>,
    /// When a search last refreshed the copy.
    pub(super) refreshed: super::search::Refreshed,
    /// What the copy's upkeep last saw of it.
    pub(super) upkeep: super::upkeep::Upkeep,
    /// The retention leases the copy holds as a replica, and persisted;
    /// a primary's are its group's tracker's.
    pub(super) leases: super::lease_state::Leases,
    /// A segment a bulk builds with the copy's lock let go.
    pub(super) building: Arc<super::primary_bulk::Building>,
    /// A merge run with the copy's lock let go.
    pub(super) merges: Arc<super::merge_runs::Merges>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.end_merge();
    }
}

/// How a copy is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum From {
    /// A new, empty shard: whatever the directory held is removed.
    Empty,
    /// The shard's own files, from this member's disk.
    Existing,
}

/// The milliseconds since the epoch, for the engine's auto-id timestamps.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `index/` and `translog/` under a copy's directory, as Java lays them out.
pub(super) fn paths(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("index"), dir.join("translog"))
}

impl Slot {
    /// Opens the copy in `dir` under `primary_term`, its documents read
    /// against `schema`.
    ///
    /// # Errors
    ///
    /// The disk, or the engine refusing the files (none to open, or
    /// corrupt).
    pub(super) fn open(
        dir: &Path,
        from: From,
        schema: Schema,
        (primary_term, allocation_id): (i64, &str),
        gate: oss_writer::index::GrowthGate,
    ) -> Result<Self, String> {
        let (index, translog) = paths(dir);
        if from == From::Empty && dir.exists() {
            std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        if from == From::Existing && !index.exists() {
            return Err(format!(
                "no shard files at [{}] to recover from",
                index.display()
            ));
        }
        for path in [&index, &translog] {
            std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let leases = super::lease_state::Leases::load(dir)
            .map_err(|e| format!("the retention leases did not load: {e}"))?;
        let disk: Arc<dyn TranslogDisk> =
            Arc::new(FsDisk::new(&translog).map_err(|e| format!("{}: {e}", translog.display()))?);
        let cell = Cell::try_new(Arc::new(FsDirectory::open(index)), |dir| {
            let dir: &FsDirectory = dir;
            let mut shard = match from {
                From::Empty => LocalShard::create(dir, disk, schema, primary_term, Box::new(now))?,
                From::Existing => {
                    let (mut shard, _) =
                        LocalShard::open(dir, disk, schema, primary_term, Box::new(now))?;
                    // What the translog replayed is searched at once, as
                    // Java refreshes after a translog recovery.
                    shard.refresh()?;
                    shard
                }
            };
            shard.set_growth_gate(gate);
            Ok(Held::Open(Box::new(shard)))
        })
        .map_err(|e: EngineError| e.to_string())?;
        Ok(Self {
            cell: Some(cell),
            // ALLOC: one id a copy opened.
            allocation_id: allocation_id.to_owned(),
            dir: dir.to_path_buf(),
            job: None,
            released: false,
            group: None,
            // ALLOC: one permit count a copy.
            permits: Arc::default(),
            view: None,
            refreshed: None,
            upkeep: super::upkeep::Upkeep::default(),
            leases,
            building: Arc::default(),
            merges: Arc::default(),
        })
    }

    /// A replica copy in `dir` that a peer recovery fills, whatever the
    /// directory holds kept for the recovery to reuse.
    pub(super) fn recovering(dir: &Path, allocation_id: &str) -> Self {
        Self {
            cell: None,
            // ALLOC: one id a copy recovered.
            allocation_id: allocation_id.to_owned(),
            dir: dir.to_path_buf(),
            job: None,
            released: false,
            group: None,
            // ALLOC: one permit count a copy.
            permits: Arc::default(),
            view: None,
            refreshed: None,
            upkeep: super::upkeep::Upkeep::default(),
            leases: super::lease_state::Leases::default(),
            building: Arc::default(),
            merges: Arc::default(),
        }
    }

    /// Starts a recovery over the copy's directory under `primary_term`,
    /// its temporary files named after `files`, whatever was open before
    /// shut: its translog replayed up to the global checkpoint it persisted
    /// when `replay`, and what to ask the source for.
    ///
    /// # Errors
    ///
    /// The copy let go, or the disk.
    pub(super) fn begin_recovery(
        &mut self,
        schema: Schema,
        (primary_term, files): (i64, &str),
        replay: bool,
    ) -> Result<Start, String> {
        if self.released {
            return Err("the copy was let go".to_owned());
        }
        self.end_merge();
        self.cell = None;
        self.group = None;
        self.view = None;
        self.refreshed = None;
        self.upkeep = super::upkeep::Upkeep::default();
        let (index, translog) = paths(&self.dir);
        for path in [&index, &translog] {
            std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        // None until the engine opens over the recovered files (see
        // `target_actions`), as Java's new copy holds none.
        self.leases = super::lease_state::Leases::default();
        let disk: Arc<dyn TranslogDisk> =
            Arc::new(FsDisk::new(&translog).map_err(|e| format!("{}: {e}", translog.display()))?);
        let mut start = None;
        let cell = Cell::new(Arc::new(FsDirectory::open(index)), |dir| {
            let dir: &FsDirectory = dir;
            let from = starting_seq_no(
                dir,
                Arc::clone(&disk),
                schema.clone(),
                primary_term,
                Box::new(now),
                replay,
            );
            let (metadata, starting_seq_no) = start_metadata(dir, disk.as_ref(), from);
            start = Some(Start {
                metadata,
                starting_seq_no,
            });
            Held::Recovering(Box::new(RecoveryTarget::new(
                dir,
                disk,
                schema,
                primary_term,
                Box::new(now),
                files,
                PENDING_CHUNKS,
            )))
        });
        self.cell = Some(cell);
        start.ok_or_else(|| "the recovery did not start".to_owned())
    }

    /// The copy's directory.
    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Runs `f` over the recovery under way; `None` when there is none.
    pub(super) fn target<T>(&mut self, f: impl FnOnce(&mut RecoveryTarget<'_>) -> T) -> Option<T> {
        self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|_, held| match held {
                Held::Recovering(target) => Some(f(target)),
                Held::Open(_) | Held::Gone => None,
            })
        })
    }

    /// Hands the finished recovery's engine over: the copy is open.
    ///
    /// # Errors
    ///
    /// No recovery, or one not finalized.
    pub(super) fn finish_recovery(&mut self) -> Result<(), String> {
        let Some(cell) = self.cell.as_mut().filter(|_| !self.released) else {
            return Err("the copy was shut during its recovery".to_owned());
        };
        cell.with_dependent_mut(|_, held| match std::mem::replace(held, Held::Gone) {
            Held::Recovering(target) => {
                let mut shard = target.into_shard().map_err(|e| e.to_string())?;
                // The operations the recovery replayed are searched at once,
                // as Java refreshes a recovered copy (`postRecovery`).
                shard.refresh().map_err(|e| e.to_string())?;
                *held = Held::Open(Box::new(shard));
                Ok(())
            }
            other => {
                *held = other;
                Err("no recovery to finish".to_owned())
            }
        })
    }

    /// Whether the copy is open: not shut, not recovering.
    pub(super) fn is_open(&mut self) -> bool {
        self.with(|_| ()).is_some()
    }

    /// Runs `f` over the open engine, then starts the merge it made due;
    /// `None` once the copy is shut, or while it recovers.
    pub(super) fn with<T>(&mut self, f: impl FnOnce(&mut LocalShard<'_>) -> T) -> Option<T> {
        let done = self.engine(f);
        self.start_due_merge();
        done
    }

    /// [`Self::with`], starting no merge.
    pub(super) fn engine<T>(&mut self, f: impl FnOnce(&mut LocalShard<'_>) -> T) -> Option<T> {
        self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|_, held| match held {
                Held::Open(shard) => Some(f(shard)),
                Held::Recovering(_) | Held::Gone => None,
            })
        })
    }

    /// Runs `f` over the open engine and, for a primary, its replication
    /// group; `None` once the copy is shut, or while it recovers.
    pub(super) fn with_group<T>(
        &mut self,
        f: impl FnOnce(&mut LocalShard<'_>, Option<&mut super::primary_group::Group>) -> T,
    ) -> Option<T> {
        let done = self.group_engine(f);
        self.start_due_merge();
        done
    }

    /// [`Self::with_group`] starting no merge, for a search.
    pub(super) fn group_engine<T>(
        &mut self,
        f: impl FnOnce(&mut LocalShard<'_>, Option<&mut super::primary_group::Group>) -> T,
    ) -> Option<T> {
        let group = self.group.as_mut();
        self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|_, held| match held {
                Held::Open(shard) => Some(f(shard, group)),
                Held::Recovering(_) | Held::Gone => None,
            })
        })
    }

    /// A primary opened here, leading its replication group over `state`.
    pub(super) fn leading(mut self, state: &ClusterState, shard: &ShardId) -> Self {
        self.lead(state, shard);
        self
    }

    /// The copy, open here, leads its replication group over `state`: a
    /// primary opened, or a replica promoted.
    pub(super) fn lead(&mut self, state: &ClusterState, shard: &ShardId) {
        let own = self.allocation_id.clone();
        // ALLOC: the copy's leases, once a primary leads.
        let leases = self.leases.current().clone();
        self.group = self
            .with(|engine| super::primary_group::Group::lead((&own, leases), engine, state, shard));
    }

    /// Runs `f` over an open primary's engine and replication group; `None`
    /// for a replica, a relocation target not yet opened by the data plane,
    /// or once the copy is shut.
    pub(super) fn with_primary<T>(
        &mut self,
        f: impl FnOnce(&mut LocalShard<'_>, &mut super::primary_group::Group) -> T,
    ) -> Option<T> {
        if self.job.is_some() {
            return None;
        }
        let group = self.group.as_mut()?;
        let done = self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|_, held| match held {
                Held::Open(shard) => Some(f(shard, group)),
                Held::Recovering(_) | Held::Gone => None,
            })
        });
        self.start_due_merge();
        done
    }

    /// Runs `f` over an open primary's directory, engine and replication
    /// group, for a recovery it is the source of.
    pub(super) fn with_source<T>(
        &mut self,
        f: impl FnOnce(&FsDirectory, &mut LocalShard<'_>, &mut super::primary_group::Group) -> T,
    ) -> Option<T> {
        let group = self.group.as_mut()?;
        self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|dir, held| match held {
                Held::Open(shard) => Some(f(dir.as_ref(), shard, group)),
                Held::Recovering(_) | Held::Gone => None,
            })
        })
    }

    /// Runs `f` over the engine of a replica copy: open, or opened by its
    /// recovery for the operations past the files, which a primary sends
    /// once it tracks the copy.
    pub(super) fn with_replica<T>(
        &mut self,
        f: impl FnOnce(&mut LocalShard<'_>) -> T,
    ) -> Option<T> {
        self.cell.as_mut().and_then(|cell| {
            cell.with_dependent_mut(|_, held| match held {
                Held::Open(shard) => Some(f(shard)),
                Held::Recovering(target) => target.engine().map(f),
                Held::Gone => None,
            })
        })
    }

    /// Reopens the open copy at its global checkpoint under `primary_term`
    /// (`IndexShard.resetEngineToGlobalCheckpoint`): synced and flushed,
    /// then opened from its safe commit with the translog replayed up to
    /// the checkpoint, so the operations above it are gone until a resync
    /// sends them again. Answers how many operations were replayed.
    ///
    /// Held under the copy's lock, as every replica phase here runs, so
    /// reads of the copy wait for it too (Java serves them from a read-only
    /// engine meanwhile). A replica carries no growth gate, so none is set
    /// on the engine reopened.
    ///
    /// # Errors
    ///
    /// The copy not open, or the engine failing: the caller then shuts the
    /// copy and lets it go.
    pub(super) fn reset_to_global_checkpoint(&mut self, primary_term: i64) -> Result<u64, String> {
        // The engine alone: a merge the flush makes due is not started only
        // to be ended below.
        let schema = self
            .engine(|s| -> Result<Schema, EngineError> {
                s.sync()?;
                s.flush(true)?;
                Ok(s.schema())
            })
            // ALLOC: one message a failed reset.
            .ok_or_else(|| "the copy is not open".to_owned())?
            .map_err(|e| e.to_string())?;
        self.end_merge();
        let dir = self
            .cell
            .take()
            // ALLOC: one message a failed reset.
            .ok_or_else(|| "the copy is not open".to_owned())?
            .into_owner();
        let (_, translog) = paths(&self.dir);
        let disk: Arc<dyn TranslogDisk> =
            // ALLOC: one message a failed reset.
            Arc::new(FsDisk::new(&translog).map_err(|e| format!("{}: {e}", translog.display()))?);
        let mut replayed = 0;
        let cell = Cell::try_new(dir, |dir| {
            let dir: &FsDirectory = dir;
            let (shard, n) = LocalShard::open_at_global_checkpoint(
                dir,
                disk,
                schema,
                primary_term,
                Box::new(now),
            )?;
            replayed = n;
            let mut shard = shard;
            // Searches see what the reset kept, not the commit it rolled
            // back to, as Java refreshes after replaying the translog.
            shard.refresh()?;
            Ok(Held::Open(Box::new(shard)))
        })
        .map_err(|e: EngineError| e.to_string())?;
        self.cell = Some(cell);
        self.view = None;
        Ok(replayed)
    }

    /// Shuts the engine, flushing first when `flush`: a request that found
    /// this slot before finds it empty, and the directory is free.
    pub(super) fn shut(&mut self, flush: bool) -> Result<(), EngineError> {
        let flushed = if flush {
            self.engine(|s| s.flush(false)).unwrap_or(Ok(()))
        } else {
            Ok(())
        };
        self.end_merge();
        self.cell = None;
        self.released = true;
        flushed
    }

    /// The open copy's directory, for a segment built without its lock.
    pub(super) fn directory(&self) -> Option<Arc<FsDirectory>> {
        self.cell
            .as_ref()
            .map(|cell| Arc::clone(cell.borrow_owner()))
    }
}
