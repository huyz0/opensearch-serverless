//! A range split under swap load over the real transport, its leader's
//! node stopped while the split is pending: every register's generation
//! moves by exactly one for each value its writer saw applied, none lost
//! and none applied twice, and each register ends at its last applied
//! value, on both sides of the cut (docs/specs/metadata-on-state AC-45).

// ARITH: test counts and deadlines; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use super::{CHILD, retry, started};
use oss_blob::SwapOutcome;
use oss_blob::state::StateStore;
use oss_state::ranges::{RangeStore, SplitOutcome};

/// The registers, ten a side of the cut at `c/10`.
const REGISTERS: usize = 20;

/// What one register's writer saw: its generation at the start and every
/// value it saw applied, in order.
struct Seen {
    key: String,
    first: u64,
    applied: Vec<u32>,
    /// How many of them applied once the split had committed.
    after: usize,
}

/// The generation and value `key` holds now.
fn now_at(store: &RangeStore<super::super::super::NodeGroups>, key: &str) -> (u64, u32) {
    retry("a read", || {
        let mut buf = [0u8; 8];
        let read = store.read(key, &mut buf).ok().flatten()?;
        let value = u32::from_le_bytes(buf[..4].try_into().ok()?);
        Some((read.generation, value))
    })
}

/// Swaps `keys` (this writer's alone) to 1, 2, 3, ... until `stop`; an
/// answer lost or refused is settled by reading the register back.
fn write_until(
    store: &RangeStore<super::super::super::NodeGroups>,
    keys: &[String],
    (split, stop): (&AtomicBool, &AtomicBool),
) -> Vec<Seen> {
    let mut seen: Vec<Seen> = keys
        .iter()
        .map(|k| Seen {
            key: k.clone(),
            first: now_at(store, k).0,
            applied: Vec::new(),
            after: 0,
        })
        .collect();
    let mut gens: Vec<u64> = seen.iter().map(|s| s.first).collect();
    let mut next = 1u32;
    while !stop.load(Ordering::Relaxed) {
        let split = split.load(Ordering::Relaxed);
        for (s, at) in seen.iter_mut().zip(gens.iter_mut()) {
            let value = next.to_le_bytes();
            match store.swap(&s.key, *at, &value) {
                Ok(SwapOutcome::Applied(g)) => {
                    assert_eq!(g, *at + 1, "{}: a swap moved two generations", s.key);
                    *at = g;
                    s.applied.push(next);
                    s.after += usize::from(split);
                }
                // A refused or lost answer: what the register holds says
                // whether the swap applied.
                Ok(SwapOutcome::Conflict(_)) | Err(_) => {
                    let (g, v) = now_at(store, &s.key);
                    if v == next {
                        assert_eq!(g, *at + 1, "{}: one value, two generations", s.key);
                        s.applied.push(next);
                        s.after += usize::from(split);
                    } else {
                        assert_eq!(g, *at, "{}: moved by someone else", s.key);
                    }
                    *at = g;
                }
            }
        }
        next += 1;
    }
    seen
}

/// The node leading `group`, if one does.
fn leading(cluster: &Cluster, group: u64) -> Option<usize> {
    (0..cluster.members.len()).find(|i| {
        cluster.members[*i]
            .groups
            .get(group)
            .and_then(|e| e.slot.get())
            .is_some_and(|s| s.status().leader)
    })
}

#[test]
fn a_split_whose_leader_stops_under_swaps_loses_and_doubles_no_generation() {
    let mut cluster = Cluster::new("split-load", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let store = started(&cluster);
    retry("bootstrap", || store.bootstrap(GROUP).ok());
    let keys: Vec<String> = (0..REGISTERS).map(|i| format!("c/{i:02}")).collect();
    for k in &keys {
        retry("a create", || store.create(k, &0u32.to_le_bytes()).ok());
    }
    let (split, stop) = (AtomicBool::new(false), AtomicBool::new(false));
    let seen: Vec<Seen> = std::thread::scope(|s| {
        let writers: Vec<_> = keys
            .chunks(5)
            .map(|mine| {
                let (store, flags) = (&store, (&split, &stop));
                s.spawn(move || write_until(store, mine, flags))
            })
            .collect();
        std::thread::sleep(Duration::from_millis(500));
        retry("begin", || {
            store.begin_split(GROUP, "c/10", CHILD, vec![0, 1, 2]).ok()
        });
        // The range's leader goes while its upper half is frozen.
        let lead = retry("the range's leader", || leading(&cluster, GROUP));
        cluster.stop(lead);
        let out = retry("finish", || match store.finish_split(GROUP) {
            Ok(SplitOutcome::Committed) => Some(SplitOutcome::Committed),
            _ => None,
        });
        assert_eq!(out, SplitOutcome::Committed);
        split.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(2));
        stop.store(true, Ordering::Relaxed);
        writers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    assert_eq!(seen.len(), REGISTERS);
    for s in &seen {
        assert!(s.after > 0, "{}: no swap applied after the split", s.key);
        let (generation, value) = now_at(&store, &s.key);
        assert_eq!(
            generation - s.first,
            s.applied.len() as u64,
            "{}: generations moved {} for {} values",
            s.key,
            generation - s.first,
            s.applied.len()
        );
        assert_eq!(Some(&value), s.applied.last(), "{}", s.key);
    }
}
