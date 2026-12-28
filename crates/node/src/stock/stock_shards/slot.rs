//! One stock shard copy this member holds: its directory on the local disk
//! and the engine over it, owned together so the copy can live in a map.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lucene_store::FsDirectory;
use oss_doc::mapping::Mapping;
use oss_stock_engine::engine::{EngineError, LocalShard};
use oss_stock_engine::translog::{FsDisk, TranslogDisk};

/// The engine over the directory it borrows.
type Local<'d> = LocalShard<'d>;

self_cell::self_cell!(
    /// The directory and the shard that borrows it.
    struct Cell {
        owner: FsDirectory,
        #[not_covariant]
        dependent: Local,
    }
);

/// A stock shard copy held here, a primary.
pub(crate) struct Slot {
    /// The engine, until the copy is shut: a request that found the slot
    /// before then finds it empty.
    cell: Option<Cell>,
    /// The copy's allocation id, as the routing table names it.
    pub(super) allocation_id: String,
    /// The copy's directory.
    dir: PathBuf,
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
    /// against `mapping`.
    ///
    /// # Errors
    ///
    /// The disk, or the engine refusing the files (none to open, or
    /// corrupt).
    pub(super) fn open(
        dir: &Path,
        from: From,
        mapping: Arc<Mapping>,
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
        let disk: Arc<dyn TranslogDisk> =
            Arc::new(FsDisk::new(&translog).map_err(|e| format!("{}: {e}", translog.display()))?);
        let cell = Cell::try_new(FsDirectory::open(index), |dir| {
            let mut shard = match from {
                From::Empty => Local::create(dir, disk, mapping, primary_term, Box::new(now))?,
                From::Existing => Local::open(dir, disk, mapping, primary_term, Box::new(now))?.0,
            };
            shard.set_growth_gate(gate);
            Ok(shard)
        })
        .map_err(|e: EngineError| e.to_string())?;
        Ok(Self {
            cell: Some(cell),
            // ALLOC: one id a copy opened.
            allocation_id: allocation_id.to_owned(),
            dir: dir.to_path_buf(),
        })
    }

    /// Runs `f` over the engine; `None` once the copy is shut.
    pub(super) fn with<T>(&mut self, f: impl FnOnce(&mut LocalShard<'_>) -> T) -> Option<T> {
        self.cell
            .as_mut()
            .map(|cell| cell.with_dependent_mut(|_, shard| f(shard)))
    }

    /// Shuts the engine, flushing first when `flush`: a request that found
    /// this slot before finds it empty, and the directory is free.
    pub(super) fn shut(&mut self, flush: bool) -> Result<(), EngineError> {
        let flushed = if flush {
            self.with(|s| s.flush(false)).unwrap_or(Ok(()))
        } else {
            Ok(())
        };
        self.cell = None;
        flushed
    }

    /// The bytes of the copy's files on disk, index and translog.
    pub(super) fn bytes(&self) -> u64 {
        fn walk(path: &Path) -> u64 {
            let Ok(entries) = std::fs::read_dir(path) else {
                return 0;
            };
            entries
                .filter_map(Result::ok)
                .map(|e| match e.metadata() {
                    Ok(m) if m.is_dir() => walk(&e.path()),
                    Ok(m) => m.len(),
                    Err(_) => 0,
                })
                .fold(0, u64::saturating_add)
        }
        walk(&self.dir)
    }
}
