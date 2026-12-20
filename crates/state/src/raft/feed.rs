//! The change feed: what each applied entry changed, kept for readers that
//! resume from an apply index (ADR 0902 slice 4). Every replica records it
//! as it applies, so a new leader serves it; a restarted one has changes
//! only from its snapshot on, and a reader further back is told `TooOld`.

use std::collections::VecDeque;

use oss_blob::register::SwapOutcome;

use super::Raft;
use crate::command::{Change, Op, Query, Reply};

/// A bounded run of the latest changes.
#[derive(Debug, Default)]
pub(super) struct Feed {
    events: VecDeque<Change>,
    bytes: usize,
    // Changes at or below this index may be missing.
    floor: u64,
}

// A page of changes stops after this many bytes of keys, well inside the
// wire's limit.
const PAGE_BYTES: usize = 1 << 20;

// What one change holds in memory besides its key.
const FIXED: usize = 48;

impl Feed {
    /// A feed that has nothing at or below `floor`.
    pub(super) fn starting_at(floor: u64) -> Self {
        Self {
            events: VecDeque::new(),
            bytes: 0,
            floor,
        }
    }

    /// Records what applying `op` as entry `index` did.
    pub(super) fn note(&mut self, index: u64, op: &Op, reply: &Reply, cap: (usize, usize)) {
        let (key, generation) = match (op, reply) {
            (
                Op::Create { key, .. } | Op::Swap { key, .. },
                Reply::Swap(SwapOutcome::Applied(g)),
            ) => (key, Some(*g)),
            (Op::Delete { key, .. }, Reply::Deleted(true)) => (key, None),
            _ => return,
        };
        self.bytes = self.bytes.saturating_add(key.len().saturating_add(FIXED));
        self.events.push_back(Change {
            index,
            key: key.clone(),
            generation,
        });
        while self.events.len() > cap.0.max(1) || self.bytes > cap.1 {
            let Some(old) = self.events.pop_front() else {
                break;
            };
            self.bytes = self
                .bytes
                .saturating_sub(old.key.len().saturating_add(FIXED));
            self.floor = old.index;
        }
    }

    /// The changes after `after` with `prefix`, or `None` when some may be
    /// missing; with the token to resume from, given the apply index, and
    /// whether the page was cut.
    fn since(
        &self,
        after: u64,
        prefix: &str,
        max: usize,
        applied: u64,
        served: &dyn Fn(&str) -> bool,
    ) -> Option<(Vec<Change>, u64, bool)> {
        // Older than kept, or from a future this replica has not applied.
        if after < self.floor || after > applied {
            return None;
        }
        let start = self.events.partition_point(|c| c.index <= after);
        let mut out = Vec::new();
        let mut token = applied;
        let mut bytes = 0_usize;
        for change in self.events.iter().skip(start) {
            if !change.key.starts_with(prefix) || !served(&change.key) {
                continue;
            }
            if out.len() >= max || bytes > PAGE_BYTES {
                // More follow: resume right after the last one returned.
                token = out.last().map_or(after, |c: &Change| c.index);
                return Some((out, token, true));
            }
            bytes = bytes.saturating_add(change.key.len().saturating_add(FIXED));
            out.push(change.clone());
        }
        Some((out, token.max(after), false))
    }
}

impl Raft {
    /// The answer to a read at the current apply index.
    pub(super) fn answer(&self, query: &Query) -> Reply {
        match query {
            Query::Changes { after, prefix, max } => {
                // `max` 0 asks where the feed is now: no changes, and the
                // apply index as the token, for a reader about to list the
                // registers so it can resume from before the list.
                if *max == 0 {
                    return Reply::Changes {
                        events: Vec::new(),
                        token: self.applied,
                    };
                }
                let max = (*max).min(10_000);
                match self.feed.since(*after, prefix, max, self.applied, &|k| {
                    let r = self.kv.range();
                    !r.outside(k) && !r.frozen(k)
                }) {
                    Some((events, token, _)) => Reply::Changes { events, token },
                    None => Reply::TooOld,
                }
            }
            Query::Watch {
                after, prefix, max, ..
            } => match after {
                None => Reply::Watched {
                    events: Vec::new(),
                    token: self.applied,
                    more: false,
                },
                Some(after) => self.watched(*after, prefix, *max),
            },
            // First byte: 1 while a member change is appended and not yet
            // committed, so the configuration may yet be taken back.
            Query::Progress => {
                if self.role != crate::Role::Leader {
                    return Reply::Refused("only the leader knows its peers");
                }
                Reply::Progress {
                    last: self.last_index(),
                    peers: self
                        .matched
                        .iter()
                        .map(|(id, m)| (*id, *m, self.active.contains(id)))
                        .collect(),
                }
            }
            Query::Members => {
                let open = self.cfg_at.last().is_some_and(|i| *i > self.commit);
                let mut bytes = vec![u8::from(open)];
                bytes.extend_from_slice(&self.members.encode());
                Reply::Members(bytes)
            }
            other => self.kv.query(other),
        }
    }
}

impl Raft {
    /// The answer to a watch from `after`, read from what this replica
    /// applied: the changes under `prefix` after it, at most `max`; `TooOld`
    /// when some may be missing or the group does not serve every key under
    /// `prefix`. A node holding a watch asks again after each apply.
    #[must_use]
    pub fn watched(&self, after: u64, prefix: &str, max: usize) -> Reply {
        if !serves_all(self.kv.range(), prefix) {
            return Reply::TooOld;
        }
        let max = max.clamp(1, 10_000);
        match self
            .feed
            .since(after, prefix, max, self.applied, &|_: &str| true)
        {
            Some((events, token, more)) => Reply::Watched {
                events,
                token,
                more,
            },
            None => Reply::TooOld,
        }
    }
}

impl Raft {
    /// Calls `key` with each register changed after apply index `after`,
    /// in log order, up to the apply index; false when some of those changes
    /// are no longer kept (nothing is called then).
    pub fn changed_since(&self, after: u64, key: &mut dyn FnMut(&str)) -> bool {
        if after < self.feed.floor || after > self.applied {
            return false;
        }
        let start = self.feed.events.partition_point(|c| c.index <= after);
        for change in self.feed.events.iter().skip(start) {
            key(&change.key);
        }
        true
    }
}

// Whether every key under `prefix` is in the group's bounds and outside a
// frozen split: the keys under a prefix run from the prefix itself up to
// before the first key that is not under it.
fn serves_all(range: &crate::range::RangeState, prefix: &str) -> bool {
    let below = |limit: &str| prefix < limit && !limit.starts_with(prefix);
    let bounds = !range.bounded
        || (range.start.as_str() <= prefix && range.end.as_deref().is_none_or(below));
    bounds && range.pending.as_ref().is_none_or(|p| below(&p.at))
}

#[cfg(any(test, feature = "sim"))]
impl Raft {
    /// Every change the feed holds, in log order, for the simulation.
    #[must_use]
    pub fn feed_events(&self) -> Vec<Change> {
        self.feed.events.iter().cloned().collect()
    }
}
