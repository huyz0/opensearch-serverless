//! A target's migration seal (ADR 0220 item 6): one register a target
//! index, `<base>migration-seals/<target uuid>`, holding the newest run
//! generation started into it (`epoch`) and the newest one sealed.
//!
//! A run's start moves the epoch on by compare-and-swap and seals every
//! earlier run, so a run another replaced can no longer write into the
//! target; its cutover seals its own generation before an alias moves, so
//! none of its copy or tail bulks still on the wire lands after the
//! target takes client writes. The holder of a target shard reads the
//! seal after a migration bulk arrives and before it applies it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::json::{Json, parse};
use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, ItemResult, Planned};

use super::super::{WriterRole, lock};

/// The most bytes of a seal register.
const MAX_SEAL_BYTES: usize = 256;

/// The most targets whose seal a holder remembers; past it, it forgets
/// them all and reads again.
const MAX_REMEMBERED: usize = 4096;

/// How many times a compare-and-swap that lost to another writer, or a
/// store that failed, is tried again.
const SWAP_TRIES: u32 = 4;

/// What a target's seal register holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seal {
    /// The newest run generation started into the target.
    pub epoch: u64,
    /// Every generation at or below this one is refused by the target.
    pub sealed: u64,
}

impl Seal {
    fn to_json(self) -> String {
        // ALLOC: one short text a write.
        format!("{{\"epoch\":{},\"sealed\":{}}}", self.epoch, self.sealed)
    }

    fn parse(text: &[u8]) -> Result<Self, String> {
        let doc = parse(text).map_err(|e| format!("a migration seal is not JSON: {}", e.reason))?;
        let number = |key: &str| match doc.get(key) {
            Some(Json::Num(n)) => n
                .parse::<u64>()
                // ALLOC: error path; one message.
                .map_err(|_| format!("a migration seal's [{key}] is not a count")),
            // ALLOC: error path; one message.
            _ => Err(format!("a migration seal has no [{key}]")),
        };
        Ok(Self {
            epoch: number("epoch")?,
            sealed: number("sealed")?,
        })
    }
}

/// The seal register of target `uuid` under `base`.
pub fn key(base: &str, uuid: &str) -> String {
    // ALLOC: one key a call.
    format!("{base}migration-seals/{uuid}")
}

/// The seal of target `uuid` and its register generation, or none when no
/// run was ever started into it: one GET.
///
/// # Errors
///
/// The store failing, or a register that is not a seal.
pub fn read(store: &dyn BlobStore, base: &str, uuid: &str) -> Result<Option<(Seal, u64)>, String> {
    let mut buf = [0u8; MAX_SEAL_BYTES];
    let Some(read) = store
        .read_register(&key(base, uuid), &mut buf)
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let text = buf.get(..read.len).unwrap_or_default();
    Ok(Some((Seal::parse(text)?, read.generation)))
}

/// Moves the seal of target `uuid` by `change`, reading it again after a
/// lost race: a GET and a conditional write a try. The seal written.
fn update(
    store: &dyn BlobStore,
    base: &str,
    uuid: &str,
    change: impl Fn(Seal) -> Result<Seal, String>,
) -> Result<Seal, String> {
    let key = key(base, uuid);
    let mut last = String::new();
    for attempt in 0..SWAP_TRIES {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(
                20u64.saturating_mul(u64::from(attempt)),
            ));
        }
        let current = match read(store, base, uuid) {
            Ok(current) => current,
            Err(e) => {
                last = e;
                continue;
            }
        };
        let next = change(current.map(|(seal, _)| seal).unwrap_or_default())?;
        let text = next.to_json();
        let written = match current {
            Some((_, generation)) => store.swap_register(&key, generation, text.as_bytes()),
            None => store.create_register(&key, text.as_bytes()),
        };
        match written {
            Ok(SwapOutcome::Applied(_)) => return Ok(next),
            Ok(SwapOutcome::Conflict(_)) => {
                "another run moved the target's seal".clone_into(&mut last)
            }
            Err(e) => last = e.to_string(),
        }
    }
    // ALLOC: error path; one message.
    Err(format!(
        "the migration seal of the target could not be moved: {last}"
    ))
}

/// Starts a run into target `uuid`: moves the epoch on and seals every
/// earlier run. The new run's generation.
///
/// # Errors
///
/// The store failing on every try.
pub fn begin(store: &dyn BlobStore, base: &str, uuid: &str) -> Result<u64, String> {
    update(store, base, uuid, |seal| {
        Ok(Seal {
            epoch: seal.epoch.saturating_add(1),
            sealed: seal.epoch.max(seal.sealed),
        })
    })
    .map(|seal| seal.epoch)
}

/// Seals run `generation` into target `uuid`, at its cutover. `false`
/// when a later run started into the target, which ended this one.
///
/// # Errors
///
/// The store failing on every try.
pub fn close(
    store: &dyn BlobStore,
    base: &str,
    uuid: &str,
    generation: u64,
) -> Result<bool, String> {
    let superseded = std::cell::Cell::new(false);
    let closed = update(store, base, uuid, |seal| {
        superseded.set(seal.epoch != generation);
        if superseded.get() {
            return Err(String::new());
        }
        // Sealed already by an earlier try whose answer was lost: written
        // again, unchanged.
        Ok(Seal {
            epoch: seal.epoch,
            sealed: generation,
        })
    });
    match closed {
        Ok(_) => Ok(true),
        Err(_) if superseded.get() => Ok(false),
        Err(e) => Err(e),
    }
}

/// Where a holder reads seals, and the seals it saw: a sealed generation
/// stays sealed, so one seen is kept and read no more.
#[derive(Default)]
pub(in crate::writer) struct Seals {
    store: OnceLock<(Arc<dyn BlobStore>, String)>,
    seen: Mutex<HashMap<String, u64>>,
}

impl Seals {
    /// Whether run `generation` into target `uuid` is sealed, reading the
    /// seal unless one seen already seals it. A holder with no store set
    /// checks nothing.
    fn sealed(&self, uuid: &str, generation: u64) -> Result<bool, String> {
        if lock(&self.seen).get(uuid).is_some_and(|s| *s >= generation) {
            return Ok(true);
        }
        let Some((store, base)) = self.store.get() else {
            return Ok(false);
        };
        let sealed = read(&**store, base, uuid)?.map_or(0, |(seal, _)| seal.sealed);
        let mut seen = lock(&self.seen);
        if seen.len() >= MAX_REMEMBERED {
            seen.clear();
        }
        let kept = seen.entry(uuid.to_owned()).or_insert(0);
        *kept = (*kept).max(sealed);
        Ok(sealed >= generation)
    }
}

impl WriterRole {
    /// Reads target seals from the registers under `base` in `store`.
    /// `false` when they were set already.
    pub fn set_migration_seals(&self, store: Arc<dyn BlobStore>, base: String) -> bool {
        self.splits.guards.seals.store.set((store, base)).is_ok()
    }

    /// Seals run `generation` into target `uuid` at its cutover, through
    /// the store set by [`Self::set_migration_seals`]. `false` when a
    /// later run started into the target; `true` with no store set.
    ///
    /// # Errors
    ///
    /// The store failing on every try.
    pub(in crate::writer) fn seal_migration(
        &self,
        uuid: &str,
        generation: u64,
    ) -> Result<bool, String> {
        match self.splits.guards.seals.store.get() {
            Some((store, base)) => close(&**store, base, uuid, generation),
            None => Ok(true),
        }
    }

    /// The results refusing `group`, when it is a migration run's bulk and
    /// that run is sealed or its seal could not be read; none lets it on.
    pub(in crate::writer) fn sealed_migration(
        &self,
        index: &IndexInfo,
        group: &[Planned<'_>],
    ) -> Option<Vec<ItemResult>> {
        let generation = group.iter().find_map(|item| item.op.action.migration)?;
        let (status, error) = match self.splits.guards.seals.sealed(&index.uuid, generation) {
            Ok(false) => return None,
            Ok(true) => (
                409,
                Exception::new(
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "migration run {generation} into [{}] is sealed: a later run or its \
                         cutover ended it",
                        index.name
                    ),
                ),
            ),
            // Told to try again: the bulk waits for a seal it can read.
            Err(e) => (
                429,
                Exception::new(
                    "es_rejected_execution_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the migration seal of [{}] could not be read: {e}",
                        index.name
                    ),
                ),
            ),
        };
        Some(
            group
                .iter()
                .map(|_| ItemResult::Failed {
                    status,
                    error: error.clone(),
                })
                // ALLOC: one result an item of the group.
                .collect(),
        )
    }
}

#[cfg(test)]
#[path = "seal_tests.rs"]
mod tests;
