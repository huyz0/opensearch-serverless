//! Moving data groups toward their place in the pool ([ADR 0909] P3): one
//! single-server step a pass, as swaps. A group with more than `r` voters
//! first sheds voters outside its target (never below `r`, never into a
//! lost majority), a caught-up target learner is promoted, and a target the
//! group does not hold is added as a learner; a learner that makes no
//! progress for [`PATIENCE`] is given up, so the next node in the ranking
//! takes its place. Without a pool, groups follow group 1's voters
//! ([`super::members_driver::plan`]).
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use oss_state::members::{MAX_MEMBERS, MAX_VOTERS, MemberOp, Members};
use oss_state::{NodeId, Reply};

use super::members_driver::{Facts, plan};
use super::pool::{Pool, parse, target};
use super::settings::Replace;

/// Learners a group catches up at once.
const MAX_LEARNERS: usize = 2;

/// How long a learner may make no progress before it is given up.
pub const PATIENCE: Duration = Duration::from_secs(600);

/// Entries a learner may trail the leader's log by and still be promoted.
const CAUGHT_UP: u64 = 64;

/// How far the leader's peers are (its answer to `Query::Progress`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The leader's last log index.
    pub last: u64,
    /// Each peer's matched index and whether it answered lately.
    pub peers: BTreeMap<NodeId, (u64, bool)>,
}

impl Progress {
    /// The progress in a reply, if it holds one.
    #[must_use]
    pub fn of(reply: Reply) -> Option<Self> {
        match reply {
            Reply::Progress { last, peers } => Some(Self {
                last,
                peers: peers.into_iter().map(|(id, m, h)| (id, (m, h))).collect(),
            }),
            _ => None,
        }
    }

    fn matched(&self, id: NodeId) -> u64 {
        self.peers.get(&id).map_or(0, |(m, _)| *m)
    }

    fn heard(&self, id: NodeId) -> bool {
        self.peers.get(&id).is_some_and(|(_, h)| *h)
    }

    fn caught_up(&self, id: NodeId) -> bool {
        self.heard(id) && self.last.saturating_sub(self.matched(id)) <= CAUGHT_UP
    }
}

// Whether removing voter `v` leaves the rest with a live majority (the
// leader counts as live). Without progress every voter counts as live: the
// answer is then only whether there may be a step.
fn safe_without(group: &Members, v: NodeId, own: NodeId, p: Option<&Progress>) -> bool {
    let rest: Vec<NodeId> = group.voters.iter().copied().filter(|x| *x != v).collect();
    let live = rest
        .iter()
        .filter(|x| **x == own || p.is_none_or(|p| p.heard(**x)))
        .count();
    !rest.is_empty() && live.saturating_mul(2) > rest.len()
}

// A voter of `pick` to remove: the ones not heard first, the leader last.
fn removal(f: &Facts<'_>, p: Option<&Progress>, pick: impl Fn(NodeId) -> bool) -> Option<MemberOp> {
    let group = f.group;
    group
        .voters
        .iter()
        .copied()
        .filter(|v| pick(*v) && safe_without(group, *v, f.own, p))
        .min_by_key(|v| (*v == f.own, *v != f.own && p.is_some_and(|p| p.heard(*v))))
        .map(|id| MemberOp::Remove { id })
}

/// What a step may use beyond the facts: the leader's progress (none: only
/// whether there may be a step), learners given up, nodes already catching
/// up another group of this node, and whether an add is still allowed in
/// this pass.
pub struct Room<'a> {
    /// The leader's progress.
    pub progress: Option<&'a Progress>,
    /// Learners given up.
    pub stuck: &'a BTreeSet<NodeId>,
    /// Nodes that are learners of another group this node leads.
    pub busy: &'a BTreeSet<NodeId>,
    /// No learner added yet in this pass.
    pub may_add: bool,
    /// Pool ids whose nodes have been out of the fleet view past the
    /// grace: left out of every target, so their voters are replaced.
    pub gone: &'a BTreeSet<NodeId>,
}

/// The step that brings `group` toward its target in `pool`, if any.
#[must_use]
pub fn plan_pool(pool: &Pool, id: u64, f: &Facts<'_>, room: &Room<'_>) -> Option<MemberOp> {
    if f.split_pending || !f.in_map {
        return None;
    }
    let group = f.group;
    let p = room.progress;
    let excluded: BTreeSet<NodeId> = group
        .removed
        .iter()
        .chain(&f.root.removed)
        .chain(room.gone)
        .copied()
        .collect();
    let want = target(pool, id, &excluded);
    // A learner given up, or one the target no longer names, leaves.
    if let Some(l) = group
        .learners
        .iter()
        .find(|l| room.stuck.contains(l) || !want.contains(l))
    {
        return Some(MemberOp::Remove { id: *l });
    }
    // A voter group 1 removed is gone for good: it leaves whatever the count.
    if let Some(op) = removal(f, p, |v| f.root.removed.contains(&v)) {
        return Some(op);
    }
    // Down to `r` voters, shedding those outside the target.
    if group.voters.len() > pool.replicas
        && let Some(op) = removal(f, p, |v| !want.contains(&v))
    {
        return Some(op);
    }
    let ready: Vec<NodeId> = group
        .learners
        .iter()
        .copied()
        .filter(|l| want.contains(l) && p.is_none_or(|p| p.caught_up(*l)))
        .collect();
    // At seven voters a caught-up learner waits for a voter outside the
    // target to leave first.
    if group.voters.len() >= MAX_VOTERS
        && !ready.is_empty()
        && let Some(op) = removal(f, p, |v| !want.contains(&v))
    {
        return Some(op);
    }
    if group.voters.len() < MAX_VOTERS
        && let Some(l) = ready.iter().max_by_key(|l| p.map_or(0, |p| p.matched(**l)))
    {
        return Some(MemberOp::Promote { id: *l });
    }
    let members = group.voters.len().saturating_add(group.learners.len());
    if room.may_add && group.learners.len() < MAX_LEARNERS && members < MAX_MEMBERS {
        let new = want.iter().find(|t| {
            !group.voters.contains(t) && !group.ever.contains(t) && !room.busy.contains(t)
        })?;
        let node = pool.node_of(*new)?.to_owned();
        return Some(MemberOp::AddLearner { id: *new, node });
    }
    None
}

/// The pool from a read of its register: `Some(None)` when unset, `None`
/// for no answer or a value that does not parse (then nothing moves).
#[must_use]
pub fn pool_of(reply: Option<Reply>) -> Option<Option<Pool>> {
    match reply? {
        Reply::Value(None) => Some(None),
        Reply::Value(Some((_, bytes))) => parse(&bytes).map(Some),
        _ => None,
    }
}

// The longest break between two looks at the fleet view that still counts
// absence as unbroken.
const LOOK_GAP: Duration = Duration::from_secs(60);

/// What a node's member driver keeps between passes when a pool exists.
#[derive(Default)]
pub struct Planner {
    pool: Option<Pool>,
    replace: Replace,
    // Each pool id seen out of the fleet view: since when, without a break.
    absent: HashMap<NodeId, Instant>,
    // The ids out past the grace in this pass.
    gone: BTreeSet<NodeId>,
    // When `absent` was last brought up to date; a longer break than `gap`
    // since restarts every absence.
    looked: Option<Instant>,
    gap: Duration,
    // Each (group, learner): its matched index when last seen to move, and
    // when.
    since: HashMap<(u64, NodeId), (u64, Instant)>,
    added: bool,
}

impl Planner {
    /// A planner replacing voters on absent nodes as `replace` says.
    #[must_use]
    pub fn new(replace: Replace) -> Self {
        Self {
            replace,
            gap: LOOK_GAP,
            ..Self::default()
        }
    }

    /// Starts a pass with the pool just read (none: groups follow group 1).
    pub fn begin(&mut self, pool: Option<Pool>) {
        self.pool = pool;
        self.added = false;
        self.gone.clear();
    }

    /// Notes which pool nodes `present` finds in this node's fleet view;
    /// `fresh` says the view itself is current (this node finds its own
    /// lease), else nothing is replaced. Ids out without a break past the
    /// grace are replaced this pass, unless more pool nodes than the brake
    /// allows are out at once. Absence counts only while observed: a stale
    /// view, or a break between looks longer than a minute (no group led,
    /// group 1 or the pool unread), starts every count again, so a node
    /// back from an outage of its own replaces nobody on the view it held.
    pub fn observe(&mut self, fresh: bool, present: &dyn Fn(&str) -> bool) {
        let now = Instant::now();
        let broke = self
            .looked
            .is_none_or(|t| now.saturating_duration_since(t) > self.gap);
        self.looked = Some(now);
        let Some(pool) = &self.pool else {
            self.absent.clear();
            return;
        };
        if !fresh || broke {
            self.absent.clear();
        }
        if !fresh {
            return;
        }
        let out: BTreeSet<NodeId> = pool
            .entries
            .iter()
            .filter(|e| !present(&e.node))
            .map(|e| e.id)
            .collect();
        self.absent.retain(|id, _| out.contains(id));
        for id in &out {
            // ALLOC: one entry a pool node, at most 512.
            self.absent.entry(*id).or_insert(now);
        }
        let Some(after) = self.replace.after else {
            return;
        };
        if out.len() > self.replace.max_absent {
            return;
        }
        self.gone = self
            .absent
            .iter()
            .filter(|(_, since)| now.saturating_duration_since(**since) >= after)
            .map(|(id, _)| *id)
            .collect();
    }

    /// Whether a pool places the groups.
    #[must_use]
    pub fn placing(&self) -> bool {
        self.pool.is_some()
    }

    /// The step for group `id`, without remembering anything.
    #[must_use]
    pub fn step(&self, id: u64, f: &Facts<'_>, progress: Option<&Progress>) -> Option<MemberOp> {
        let Some(pool) = &self.pool else {
            return plan(f);
        };
        let stuck: BTreeSet<NodeId> = f
            .group
            .learners
            .iter()
            .filter(|l| {
                self.since
                    .get(&(id, **l))
                    .is_some_and(|(_, t)| t.elapsed() >= PATIENCE)
            })
            .copied()
            .collect();
        let busy: BTreeSet<NodeId> = self
            .since
            .keys()
            .filter(|(g, _)| *g != id)
            .map(|(_, l)| *l)
            .collect();
        let room = Room {
            progress,
            stuck: &stuck,
            busy: &busy,
            may_add: !self.added,
            gone: &self.gone,
        };
        plan_pool(pool, id, f, &room)
    }

    /// Remembers the learners of `group` and how far each is, forgetting
    /// the ones it no longer has; a learner's clock restarts when it moves.
    pub fn note(&mut self, id: u64, group: &Members, progress: Option<&Progress>) {
        self.since
            .retain(|(g, l), _| *g != id || group.learners.contains(l));
        let now = Instant::now();
        for l in &group.learners {
            let matched = progress.map_or(0, |p| p.matched(*l));
            // ALLOC: one entry a learner of a led group, at most 2 a group.
            let entry = self.since.entry((id, *l)).or_insert((matched, now));
            if matched > entry.0 {
                *entry = (matched, now);
            }
        }
    }

    /// Records a step taken: one learner added a pass.
    pub fn took(&mut self, op: &MemberOp) {
        if matches!(op, MemberOp::AddLearner { .. }) {
            self.added = true;
        }
    }

    /// Forgets groups this node no longer leads.
    pub fn keep(&mut self, led: &[u64]) {
        self.since.retain(|(g, _), _| led.contains(g));
    }
}

#[cfg(test)]
mod tests;
