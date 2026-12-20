//! The root's side of remote exports ([ADR 0909] P7): for each data group
//! this node does not hold, ask the group's likely holders until its leader
//! takes the ask, then ask it again each second until the export is done.
//! A group whose snapshot the last set already names costs one call and no
//! object-store request.
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oss_state::backup::Entry;
use oss_state::range::RangeState;
use oss_transport::actions::state::{BACKUP_ACTION, StateFrame};
use oss_transport::stream::Input;

use super::EXPORT_WAIT;
use super::wire::{Answer, Ask};
use crate::state_role::NodeGroups;

/// How long one ask may take: it is answered at once.
const ASK_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a running export is asked about.
const POLL: Duration = Duration::from_secs(1);
/// Passes over every holder with no leader found before a group fails the
/// round.
const MAX_MISSES: u32 = 30;

/// One remote group's snapshot for a set.
#[derive(Clone, Debug)]
pub(super) struct Got {
    /// Its bounds, for the tiling check.
    pub range: RangeState,
    /// Its new entry; `None` when the last set's entry still holds.
    pub entry: Option<Entry>,
}

/// Remote exports through the nodes `groups` reaches.
pub struct Remote {
    groups: Arc<NodeGroups>,
    fingerprint: u64,
}

// Where one group's ask stands.
struct Asking {
    ask: Ask,
    holders: Vec<String>,
    at: usize,
    next: Instant,
    misses: u32,
    // The last failure a holder gave, for the round's reason.
    last: String,
}

impl Asking {
    // The next holder is tried; after a whole pass, a second's pause.
    fn move_on(&mut self, now: Instant) {
        self.at = self.at.saturating_add(1);
        if self.at.is_multiple_of(self.holders.len().max(1)) {
            self.misses = self.misses.saturating_add(1);
            self.next = now.checked_add(POLL).unwrap_or(now);
        }
    }
}

impl Remote {
    /// Remote exports over `groups`, to the target `fingerprint` names.
    #[must_use]
    pub fn new(groups: Arc<NodeGroups>, fingerprint: u64) -> Self {
        Self {
            groups,
            fingerprint,
        }
    }

    /// The snapshots of `want` (group, its entry in the last set).
    ///
    /// # Errors
    /// A group's leader failed, or none answered in time: the round is
    /// tried again.
    pub(super) fn collect(
        &self,
        want: &[(u64, Option<&Entry>)],
        halt: &AtomicBool,
    ) -> Result<BTreeMap<u64, Got>, String> {
        let now = Instant::now();
        // ALLOC: one entry a remote group, at most the groups the map names.
        let mut pending: Vec<Asking> = want
            .iter()
            .map(|(group, have)| Asking {
                ask: Ask {
                    group: *group,
                    have_index: have.map_or(0, |e| e.index),
                    have_key: have.map(|e| e.key.clone()).unwrap_or_default(),
                    target: self.fingerprint,
                },
                holders: self.groups.holders(*group),
                at: 0,
                next: now,
                misses: 0,
                last: String::new(),
            })
            .collect();
        let deadline = now
            .checked_add(EXPORT_WAIT.saturating_mul(2))
            .unwrap_or(now);
        let peer = self.groups.peer();
        let mut got = BTreeMap::new();
        while !pending.is_empty() {
            let now = Instant::now();
            if halt.load(Ordering::Acquire) {
                return Err("the backup is stopping".to_owned());
            }
            if now >= deadline {
                return Err(format!("{} groups gave no export in time", pending.len()));
            }
            let mut i = 0;
            while let Some(a) = pending.get_mut(i) {
                if a.next > now {
                    i = i.saturating_add(1);
                    continue;
                }
                if a.misses >= MAX_MISSES || a.holders.is_empty() {
                    return Err(format!(
                        "no leader of group {} took the export ({})",
                        a.ask.group, a.last
                    ));
                }
                let at = a.at.checked_rem(a.holders.len()).unwrap_or(0);
                let Some(node) = a.holders.get(at).cloned() else {
                    return Err(format!("no holder of group {}", a.ask.group));
                };
                let frame = StateFrame {
                    group: a.ask.group,
                    body: a.ask.encode(),
                    ..StateFrame::default()
                };
                let answer = peer
                    .call(&node, BACKUP_ACTION, &frame, ASK_TIMEOUT)
                    .ok()
                    .and_then(|bytes| StateFrame::read(&mut Input::new(&bytes)).ok())
                    .and_then(|f| Answer::decode(&f.body));
                let done = match answer {
                    Some(Answer::Working | Answer::Busy) => {
                        a.next = now.checked_add(POLL).unwrap_or(now);
                        None
                    }
                    Some(Answer::Unchanged(range)) => Some(Got { range, entry: None }),
                    Some(Answer::Done(entry, range)) if entry.group == a.ask.group => Some(Got {
                        range,
                        entry: Some(entry),
                    }),
                    // A failure on one holder (a stale leader, a store
                    // error) is tried on the next.
                    Some(Answer::Failed(why)) => {
                        a.last = format!("{node}: {why}");
                        a.move_on(now);
                        None
                    }
                    // Not the leader, not held, behind, another target, a
                    // malformed answer or no answer: the next holder.
                    _ => {
                        a.move_on(now);
                        None
                    }
                };
                match done {
                    Some(g) => {
                        got.insert(a.ask.group, g);
                        pending.swap_remove(i);
                    }
                    None => i = i.saturating_add(1),
                }
            }
            if !pending.is_empty() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Ok(got)
    }
}
