//! When a range splits ([ADR 0906]): the leader of a range looks at how full
//! it is, and when its registers pass a share of the group's byte cap it
//! cuts the range at half the bytes and drives the split to its end. It
//! never splits the root group, never has two splits at once, leaves a range
//! alone for a while after one, and holds no more groups than the node's cap.
//!
//! [ADR 0906]: ../../../../docs/adr/0906-the-state-role-splits-its-keys-into-ranges.md

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::command::{Query, Reply};
use oss_state::range::RangeState;
use oss_state::ranges::{Groups, ROOT, RangeStore, SplitOutcome};
use oss_state::wire::Request;

use super::groups::GroupSet;
use super::node_groups::NodeGroups;

/// How a leader decides to split.
#[derive(Clone, Debug)]
pub struct SplitSettings {
    /// Whether leaders split at all.
    pub enabled: bool,
    /// The share of the byte cap, in percent, at which a range splits.
    pub percent: u64,
    /// How often a leader looks.
    pub check: Duration,
    /// How long a range is left alone after a split or an attempt.
    pub cooldown: Duration,
    /// The most groups the node holds.
    pub max_groups: usize,
}

/// How long a split may take before it is abandoned.
const SPLIT_BUDGET: Duration = Duration::from_secs(60);

/// Whether a range with these answers splits now: it is not the root, no
/// split is pending, the registers pass `percent` of the cap, there is a key
/// to cut at inside the range, and the node holds fewer than `max_groups`.
#[must_use]
pub fn should_split(
    group: u64,
    (used, max, at): (u64, u64, Option<&str>),
    range: &RangeState,
    held: usize,
    settings: &SplitSettings,
) -> bool {
    let Some(at) = at else {
        return false;
    };
    group != ROOT
        && settings.enabled
        && range.pending.is_none()
        && max > 0
        && used.saturating_mul(100) >= max.saturating_mul(settings.percent)
        && held < settings.max_groups
        && at > range.start.as_str()
        && range.end.as_deref().is_none_or(|e| at < e)
}

/// The thread that splits this node's leading ranges.
pub struct Splitter {
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl Splitter {
    /// Starts the thread over `groups`, splitting through `store`.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(
        groups: Arc<GroupSet>,
        store: RangeStore<NodeGroups>,
        settings: SplitSettings,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("state-split".to_owned())
            .spawn(move || run(&groups, &store, &settings, &flag))?;
        Ok(Self {
            stop,
            join: Mutex::new(Some(join)),
        })
    }

    /// Stops the thread and waits for it.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let join = self
            .join
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(j) = join {
            let _ = j.join();
        }
    }
}

impl Drop for Splitter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn nap(stop: &AtomicBool, total: Duration) {
    let until = Instant::now()
        .checked_add(total)
        .unwrap_or_else(Instant::now);
    while !stop.load(Ordering::SeqCst) && Instant::now() < until {
        thread::sleep(Duration::from_millis(50).min(total));
    }
}

fn run(groups: &GroupSet, store: &RangeStore<NodeGroups>, s: &SplitSettings, stop: &AtomicBool) {
    let mut last: HashMap<u64, Instant> = HashMap::new();
    // The applied index at which a group was last found with nothing to
    // split: it is not asked again until it applied more, so an idle
    // group is left quiet (ADR 0909 P5).
    let mut unchanged: HashMap<u64, u64> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        let mut ids = groups.ids();
        ids.sort_unstable();
        unchanged.retain(|g, _| ids.contains(g));
        for id in ids {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            if last.get(&id).is_some_and(|t| t.elapsed() < s.cooldown) {
                continue;
            }
            if try_split(groups, store, s, (id, &mut unchanged), stop) {
                last.insert(id, Instant::now());
            }
        }
        nap(stop, s.check);
    }
}

// Looks at one group and splits it if it leads and should. True when a
// split was begun, finished or not.
fn try_split(
    groups: &GroupSet,
    store: &RangeStore<NodeGroups>,
    s: &SplitSettings,
    (id, unchanged): (u64, &mut HashMap<u64, u64>),
    stop: &AtomicBool,
) -> bool {
    let Some(entry) = groups.get(id) else {
        return false;
    };
    let Some(service) = entry.slot.get() else {
        return false;
    };
    let status = service.status();
    if !status.leader || id == ROOT || unchanged.get(&id) == Some(&status.applied) {
        return false;
    }
    let wait = Duration::from_secs(2);
    let Reply::SplitPoint { used, max, at } = service.call(Request::Query(Query::SplitPoint), wait)
    else {
        return false;
    };
    let Reply::Range(range) = service.call(Request::Query(Query::Range), wait) else {
        return false;
    };
    if !should_split(
        id,
        (used, max, at.as_deref()),
        &range,
        groups.ids().len(),
        s,
    ) {
        // Only a group too small to split is left until it applies more:
        // a refusal for this node's own reasons (no room for a group) may
        // change without the group changing.
        if range.pending.is_none() && used.saturating_mul(100) < max.saturating_mul(s.percent) {
            // ALLOC: one entry a group this node holds, at most max_groups.
            unchanged.insert(id, status.applied);
        }
        return false;
    }
    let (Some(at), Some(draw)) = (at, store.groups().draw()) else {
        return false;
    };
    // The group's current voters, as its driver last reported them. A group
    // with a learner is moving between nodes: it splits once the move ends.
    let replicas = service.voters();
    let moving = service.members().is_some_and(|m| !m.learners.is_empty());
    if replicas.is_empty() || moving {
        return false;
    }
    // A child's id is a random 62-bit draw above every small id: unique to
    // all but a negligible chance, whatever the depth of the split.
    let child = (draw >> 2) | (1 << 62);
    if groups.get(child).is_some() {
        return false;
    }
    // A refusal counts as an attempt: the range is left alone for a while.
    if store.begin_split(id, &at, child, replicas).is_err() {
        return true;
    }
    drive(store, id, stop);
    true
}

// Drives group `id`'s pending split to its end, or abandons it when the
// child does not serve in time.
fn drive(store: &RangeStore<NodeGroups>, id: u64, stop: &AtomicBool) {
    let until = Instant::now()
        .checked_add(SPLIT_BUDGET)
        .unwrap_or_else(Instant::now);
    while !stop.load(Ordering::SeqCst) && Instant::now() < until {
        match store.finish_split(id) {
            Ok(SplitOutcome::Committed | SplitOutcome::Cancelled | SplitOutcome::Idle) => {
                return;
            }
            Ok(SplitOutcome::Waiting) | Err(_) => nap(stop, Duration::from_millis(200)),
        }
    }
    // Out of time or stopping: the child never served, so the range gets its
    // upper half back.
    let _ = store.abort_split(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> SplitSettings {
        SplitSettings {
            enabled: true,
            percent: 50,
            check: Duration::from_secs(1),
            cooldown: Duration::from_secs(1),
            max_groups: 4,
        }
    }

    fn range(start: &str, end: Option<&str>) -> RangeState {
        RangeState {
            bounded: true,
            start: start.to_owned(),
            end: end.map(str::to_owned),
            ..RangeState::default()
        }
    }

    #[test]
    fn a_range_splits_only_when_full_enough_with_room_and_a_key_inside_it() {
        let s = settings();
        let r = range("b", Some("m"));
        let full = (60, 100, Some("f"));
        assert!(should_split(2, full, &r, 1, &s));
        // Below the share, no key, a key outside the range, the root, off,
        // a pending split, or no room for another group.
        assert!(!should_split(2, (49, 100, Some("f")), &r, 1, &s));
        assert!(!should_split(2, (60, 100, None), &r, 1, &s));
        assert!(!should_split(2, (60, 100, Some("b")), &r, 1, &s));
        assert!(!should_split(2, (60, 100, Some("m")), &r, 1, &s));
        assert!(!should_split(ROOT, full, &r, 1, &s));
        let off = SplitSettings {
            enabled: false,
            ..s.clone()
        };
        assert!(!should_split(2, full, &r, 1, &off));
        assert!(!should_split(2, full, &r, 4, &s));
        let mut pending = r.clone();
        pending.pending = Some(oss_state::range::Pending {
            at: "g".into(),
            child: 9,
            replicas: vec![0],
            digest: 0,
            len: 0,
        });
        assert!(!should_split(2, full, &pending, 1, &s));
    }
}
