//! Replaying the held shards' pin logs at start, before the extents are
//! rebuilt: the extents a shard on node disks pins are the ones the
//! rebuild must never delete (docs/specs/ebs-accept, EA-vi design).

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use oss_cluster::pins::ShardPins;

use super::super::Shared;
use super::super::named::held_name;
use super::super::pin_log::PinFiles;
use super::{Held, borrowed, pinned_bytes};

/// Replays the pin logs of `files` into `shared` before any copy or
/// eviction: every held shard's pins named again under its held name, with
/// no cap (the pins were taken within it). Returns the logs cut short.
///
/// # Errors
///
/// A log could not be read, cut or removed, or a shard on node disks pins
/// more extents than the bound holds.
pub(in crate::local_copy) fn restore(files: &PinFiles, shared: &Shared) -> std::io::Result<u64> {
    let replayed = files.replay()?;
    let mut named = shared.named.lock().unwrap_or_else(PoisonError::into_inner);
    let mut pins = shared.pins.lock().unwrap_or_else(PoisonError::into_inner);
    for (shard, index, on_disks, replayed_pins, log) in replayed.shards {
        let pinned = replayed_pins.pinned();
        let name = held_name(&shard);
        if named.pin(&name, &borrowed(&pinned), usize::MAX).is_none() {
            // More pins than the index holds now: the bound shrank. A
            // shard on node disks stops the start, its log kept: its
            // files may be the only copies (docs/specs/ebs-accept, EA-vi
            // design). Any other is given up, so a writer's increment is
            // answered `NeedWhole`.
            if on_disks {
                // ALLOC: one message, the start then stops.
                return Err(std::io::Error::other(format!(
                    "the pins of {shard}, on node disks, pass the local copies' extent bound: raise it"
                )));
            }
            files.remove(&shard)?;
            shared.discarded.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        // The keys the named extents hold, shared with the pins.
        let mut shared_keys = ShardPins::new();
        for (key, set) in replayed_pins.each() {
            shared_keys.restore(key, set.iter().map(|(k, o, l)| (named.intern(k), *o, *l)));
        }
        for key in replayed_pins.claims() {
            shared_keys.restore_claim(key);
        }
        pins.stored = pins.stored.saturating_add(shared_keys.stored());
        let bytes = pinned_bytes(&shared_keys);
        pins.bytes = pins.bytes.saturating_add(bytes);
        // ALLOC: one entry a held shard, bounded by the pins' share of the index.
        pins.by_shard.insert(
            shard,
            Held {
                pins: shared_keys,
                bytes,
                log,
                index: index.map(Arc::from),
                on_disks,
                touched: None,
            },
        );
    }
    shared
        .discarded
        .fetch_add(replayed.discarded, Ordering::Relaxed);
    Ok(replayed.torn)
}

/// Every run a held shard on node disks pins, after [`restore`], by key.
pub(in crate::local_copy) fn on_disks_runs(shared: &Shared) -> HashMap<Arc<str>, Vec<(u64, u64)>> {
    let pins = shared.pins.lock().unwrap_or_else(PoisonError::into_inner);
    // ALLOC: one entry a run a shard on node disks pins, once at start.
    let mut runs: HashMap<Arc<str>, Vec<(u64, u64)>> = HashMap::new();
    for held in pins.by_shard.values().filter(|held| held.on_disks) {
        for (key, offset, len) in held.pins.pinned() {
            // ALLOC: as above.
            runs.entry(key).or_default().push((offset, len));
        }
    }
    runs
}

/// Whether the file holding `len` bytes of `key` from `offset` holds any
/// byte of `runs` (an extent file may hold several touching runs).
pub(in crate::local_copy) fn holds_any(runs: &[(u64, u64)], offset: u64, len: u64) -> bool {
    let end = offset.saturating_add(len);
    runs.iter()
        .any(|&(o, l)| o < end && offset < o.saturating_add(l))
}
