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
    /// missing; with the token to resume from, given the apply index.
    fn since(
        &self,
        after: u64,
        prefix: &str,
        max: usize,
        applied: u64,
        served: &dyn Fn(&str) -> bool,
    ) -> Option<(Vec<Change>, u64)> {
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
                return Some((out, token));
            }
            bytes = bytes.saturating_add(change.key.len().saturating_add(FIXED));
            out.push(change.clone());
        }
        Some((out, token.max(after)))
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
                    Some((events, token)) => Reply::Changes { events, token },
                    None => Reply::TooOld,
                }
            }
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

#[cfg(any(test, feature = "sim"))]
impl Raft {
    /// Every change the feed holds, in log order, for the simulation.
    #[must_use]
    pub fn feed_events(&self) -> Vec<Change> {
        self.feed.events.iter().cloned().collect()
    }
}
