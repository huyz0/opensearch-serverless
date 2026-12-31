//! A target's migration seal (ADR 0220 item 6): one register a target
//! index, `<base>migration-seals/<target uuid>`, holding the newest run
//! generation started into it (`epoch`) and the newest one sealed.
//!
//! A run's start moves the epoch on by compare-and-swap and seals every
//! earlier run, so a run another replaced can no longer write into the
//! target; its cutover seals its own generation before an alias moves, so
//! none of its copy or tail bulks still on the wire lands after the
//! target takes client writes. The holder of a target shard reads the
//! seal under the shard's lock, just before it applies a migration group.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use oss_blob::BlobStore;
use oss_blob::register::SwapOutcome;
use oss_doc::mapping::MappingError;
use oss_doc::mapping::json::{Json, parse};
use oss_writer::bulk::{IndexInfo, Planned};
use oss_writer::index::Refused;

use super::super::apply_group::{Applied, apply_group};
use super::super::slot::ShardSlot;
use super::super::{Failure, WriterRole, lock};

/// The type a sealed run's write is refused with: neither a version
/// conflict its sender would count superseded, nor a 429 it would retry.
pub const SEALED: &str = "migration_sealed_exception";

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
/// lost race: a GET and a conditional write a try, none begun past
/// `deadline`. The seal written.
fn update(
    store: &dyn BlobStore,
    (base, uuid): (&str, &str),
    deadline: Option<Instant>,
    change: impl Fn(Seal) -> Result<Seal, String>,
) -> Result<Seal, String> {
    let key = key(base, uuid);
    let mut last = String::new();
    for attempt in 0..SWAP_TRIES {
        if attempt > 0 {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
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
    update(store, (base, uuid), None, |seal| {
        Ok(Seal {
            epoch: seal.epoch.saturating_add(1),
            sealed: seal.epoch.max(seal.sealed),
        })
    })
    .map(|seal| seal.epoch)
}

/// Moves the target's seal on for a resume of run `generation`, as
/// [`begin`] does, unless that run sealed itself (it reached its cutover)
/// or a later run began: `Ok(Err(why))` then, and nothing written. Checked
/// in the same compare-and-swap that moves it, so a cutover landing first
/// is seen.
///
/// # Errors
///
/// The store failing, or a seal that is not one.
pub fn resume(
    store: &dyn BlobStore,
    base: &str,
    uuid: &str,
    generation: u64,
) -> Result<Result<u64, String>, String> {
    let refused = std::cell::RefCell::new(None);
    let moved = update(store, (base, uuid), None, |seal| {
        // A later run sealed it, or it sealed itself at its cutover.
        let why = if seal.epoch != generation {
            Some("a later run into its target began since")
        } else if seal.sealed >= generation {
            Some("its run reached its cutover: the target already holds its documents")
        } else {
            None
        };
        if let Some(why) = why {
            *refused.borrow_mut() = Some(why.to_owned());
            return Err(String::new());
        }
        Ok(Seal {
            epoch: seal.epoch.saturating_add(1),
            sealed: seal.epoch.max(seal.sealed),
        })
    });
    match (moved, refused.into_inner()) {
        (_, Some(why)) => Ok(Err(why)),
        (Ok(seal), None) => Ok(Ok(seal.epoch)),
        (Err(e), None) => Err(e),
    }
}

/// Seals run `generation` into target `uuid`, at its cutover, trying again
/// until `deadline`. `false` when a later run started into the target,
/// which ended this one.
///
/// # Errors
///
/// The store failing on every try.
pub fn close(
    store: &dyn BlobStore,
    (base, uuid): (&str, &str),
    generation: u64,
    deadline: Option<Instant>,
) -> Result<bool, String> {
    let superseded = std::cell::Cell::new(false);
    let closed = update(store, (base, uuid), deadline, |seal| {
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
        deadline: Instant,
    ) -> Result<bool, String> {
        match self.splits.guards.seals.store.get() {
            Some((store, base)) => close(&**store, (base, uuid), generation, Some(deadline)),
            None => Ok(true),
        }
    }

    /// Applies `group` to `slot`, which the caller holds locked, unless it
    /// is a migration run's bulk and that run is sealed (refused 400) or
    /// its seal cannot be read (refused 429, to be tried again). Checked
    /// under the shard's lock, so a client write after the cutover, which
    /// takes the same lock, comes after every migration write let on.
    pub(in crate::writer) fn apply_unsealed<'g>(
        &self,
        slot: &mut ShardSlot,
        index: &IndexInfo,
        group: &'g [Planned<'g>],
    ) -> Applied<'g> {
        if slot.sealed() {
            let reason = super::moving::sealed_reason(index, slot.key().shard);
            return Applied {
                // ALLOC: one outcome an item of the group.
                outcomes: group
                    .iter()
                    .map(|_| Err(Failure::Unavailable(reason.clone())))
                    .collect(),
                records: Vec::new(),
                staged: Vec::new(),
            };
        }
        let guard = self.splits.guards.get(&index.uuid);
        let Some(generation) = group.iter().find_map(|item| item.op.action.migration) else {
            return apply_group(slot, group, guard);
        };
        // The sealed reason, or why the seal could not be read.
        let refusal = match self.splits.guards.seals.sealed(&index.uuid, generation) {
            Ok(false) => return apply_group(slot, group, guard),
            // ALLOC: error path; one message.
            Ok(true) => Ok(format!(
                "migration run {generation} into [{}] is sealed: a later run or its cutover \
                 ended it",
                index.name
            )),
            // ALLOC: error path; one message.
            Err(e) => Err(format!(
                "the migration seal of [{}] could not be read: {e}",
                index.name
            )),
        };
        let outcomes = group
            .iter()
            .map(|_| {
                Err(match &refusal {
                    Ok(reason) => Failure::Refused(Refused::Mapping(MappingError {
                        ty: SEALED,
                        reason: reason.clone(),
                        caused_by: None,
                    })),
                    Err(reason) => Failure::Throttled(reason.clone()),
                })
            })
            // ALLOC: one outcome an item of the group.
            .collect();
        Applied {
            outcomes,
            records: Vec::new(),
            staged: Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "seal_tests.rs"]
mod tests;
