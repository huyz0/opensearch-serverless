//! The thread that runs the node's pack collection pass.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::BlobStore;
use oss_cluster::lease::{LeaseClock, Membership};
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_writer::pack::Collected;

use super::renew::Renewal;
use crate::pack_holds::HoldLimits;
use crate::pack_pass::{PackPass, PackPassParts, StockPass};

/// How often the thread asks whether this node is elected for the window:
/// the judge's sighting gap, so a second sighting is never late by more.
const EVERY: Duration = Duration::from_secs(60);

/// The most packs one node's judge tracks.
const MAX_TRACKED: usize = 100_000;

/// What one tracked pack costs the judge: its map entry and key, rounded up.
const ENTRY_BYTES: usize = 128;

/// What a pass reads of the views.
const LIMITS: HoldLimits = HoldLimits {
    max_records: 10_000,
    max_pins: 100_000,
    record_bytes: 1 << 16,
};

/// Starts the pass when the node packs with collection on; `None` otherwise,
/// and when the thread cannot start.
pub(super) fn collect_packs(
    node: &crate::assemble::Config,
    boot: &super::NodeConfig,
    store: &Arc<dyn BlobStore>,
    membership: &Arc<Membership>,
    clock: &Arc<dyn LeaseClock>,
    budget: &MemoryBudget,
) -> Option<Renewal> {
    let collect = node.node_packs.as_ref().is_some_and(|p| p.collect);
    let registers = node.registers.clone();
    collect_packs_as(
        (collect, registers),
        boot,
        (store, membership, clock, budget),
        None,
    )
}

/// [`collect_packs`] when `collect`, over the commit registers' homes
/// `registers`, with what a stock member adds to each pass.
pub(crate) fn collect_packs_as(
    (collect, registers): (bool, crate::meta_registers::MetaRegisters),
    boot: &super::NodeConfig,
    (store, membership, clock, budget): (
        &Arc<dyn BlobStore>,
        &Arc<Membership>,
        &Arc<dyn LeaseClock>,
        &MemoryBudget,
    ),
    stock: Option<StockPass>,
) -> Option<Renewal> {
    if !collect {
        return None;
    }
    let (cap, held) = reserve_tracking(budget);
    if cap < MAX_TRACKED {
        oss_obs::warn!(
            "pack collection tracks fewer packs than wanted: the open-indexes pool is short",
            tracks = cap
        );
    }
    let (members, ticking, pit_clock) =
        (Arc::clone(membership), Arc::clone(clock), Arc::clone(clock));
    spawn(
        Parts {
            store: Arc::clone(store),
            registers,
            base: boot.base.clone(),
            node_id: boot.node_id.clone(),
            stock,
        },
        EVERY,
        Box::new(move || {
            members
                .current()
                .iter()
                .map(|lease| lease.node_id.clone())
                .collect()
        }),
        Arc::new(move || u64::try_from(ticking.now_millis()).unwrap_or(0)),
        pit_clock,
        Tracking { cap, held },
    )
}

/// What tracking is allowed: the cap and the pool bytes that pay for it.
struct Tracking {
    cap: usize,
    /// Held for the life of the thread.
    held: Option<Reservation>,
}

/// Reserves the tracking from the open-indexes pool: the whole cap when it
/// fits, otherwise as many packs as the pool has room for (none, if none).
fn reserve_tracking(budget: &MemoryBudget) -> (usize, Option<Reservation>) {
    if let Ok(held) = budget.try_reserve(Pool::OpenIndexes, MAX_TRACKED.saturating_mul(ENTRY_BYTES))
    {
        return (MAX_TRACKED, Some(held));
    }
    let fit = budget.available(Pool::OpenIndexes) / ENTRY_BYTES;
    match budget.try_reserve(Pool::OpenIndexes, fit.saturating_mul(ENTRY_BYTES)) {
        Ok(held) if fit > 0 => (fit, Some(held)),
        _ => (0, None),
    }
}

/// The log line for a pass that stopped tracking at `cap`, if it did.
fn cap_line(collected: &Collected, cap: usize) -> Option<String> {
    collected
        .at_cap
        .then(|| format!("pack collection stopped tracking new packs at its cap of {cap}"))
}

/// Where the pass runs.
struct Parts {
    store: Arc<dyn BlobStore>,
    registers: crate::meta_registers::MetaRegisters,
    base: String,
    node_id: String,
    stock: Option<StockPass>,
}

/// The pass on a thread of its own, every `every`.
fn spawn(
    parts: Parts,
    every: Duration,
    members: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
    pit_clock: Arc<dyn LeaseClock>,
    tracking: Tracking,
) -> Option<Renewal> {
    let Tracking { cap, held } = tracking;
    let pits = parts
        .registers
        .pits(
            Arc::clone(&parts.store),
            &parts.base,
            Arc::new(move || u64::try_from(pit_clock.now_millis()).unwrap_or(0)),
        )
        .ok()?;
    let pass = PackPass::new(PackPassParts {
        store: parts.store,
        base: parts.base,
        registers: parts.registers,
        node_id: parts.node_id,
        pits: Arc::new(pits),
        limits: LIMITS,
        max_tracked: cap,
        members,
        now: Box::new(move || now()),
        stock: parts.stock,
    });
    Renewal::spawn_named("pack-collect", every, move || {
        // The pool bytes stay held while the thread runs.
        let _held = &held;
        // A failed pass is tried again at the next tick.
        match pass.run() {
            Ok(collected) => {
                if let Some(line) = cap_line(&collected, cap) {
                    oss_obs::warn!("pack collection", detail = &line);
                }
            }
            Err(error) => {
                oss_obs::warn!("pack collection pass failed", error = &error.to_string());
            }
        }
    })
    .ok()
}

#[cfg(test)]
#[path = "pack_collect_tests.rs"]
mod tests;
