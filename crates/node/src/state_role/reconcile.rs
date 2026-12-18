//! What a node holds against what the root says ([ADR 0906] addendum): a
//! group no one told this node of starts only when the root's map names it,
//! and a child directory found at boot that the root never named and no
//! pending split claims is dropped.
//!
//! [ADR 0906]: ../../../../docs/adr/0906-the-state-role-splits-its-keys-into-ranges.md

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use oss_state::ranges::RangeStore;

use super::children::ChildStarter;
use super::handlers::Joiner;
use super::node_groups::NodeGroups;
use super::{BOOT_GROUP, FIRST_RANGE};

/// The first wait after a refusal, doubled to [`LONGEST_DENIAL`].
const FIRST_DENIAL: Duration = Duration::from_secs(1);
const LONGEST_DENIAL: Duration = Duration::from_secs(30);
/// How often and how long a reopened child is checked against the root.
const RECONCILE_EVERY: Duration = Duration::from_secs(5);
const RECONCILE_PASSES: u32 = 60;
/// Refusals remembered.
const MAX_DENIED: usize = 1024;

/// What a node may ask of the root and the groups to check a child.
pub trait Roots: Send + Sync {
    /// Whether the root's map names `group`; `None` when the root did not
    /// answer.
    fn in_map(&self, group: u64) -> Option<bool>;

    /// Whether a split of `parent` is pending for `group`; `None` when
    /// `parent` did not answer.
    fn pending(&self, parent: u64, group: u64) -> Option<bool>;

    /// [`Self::in_map`], from an answer at most a second old when there is
    /// one: for the many unverified frames a node may be sent, never for a
    /// decision to drop.
    fn in_map_recent(&self, group: u64) -> Option<bool> {
        self.in_map(group)
    }

    /// The pool in group 1 ([ADR 0909] P1), from an answer at most a second
    /// old when there is one: `Some(None)` when unset or unparsable, `None`
    /// when group 1 did not answer.
    ///
    /// [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
    fn pool_recent(&self) -> Option<Option<super::pool::Pool>> {
        Some(None)
    }
}

/// [`Roots`] over a [`RangeStore`].
pub struct RootsOver(
    Arc<RangeStore<NodeGroups>>,
    Mutex<Option<(Instant, Vec<u64>)>>,
    Mutex<Option<(Instant, Option<super::pool::Pool>)>>,
);

/// How long a read of the map answers the questions of unverified frames.
const RECENT: Duration = Duration::from_secs(1);

impl RootsOver {
    /// Questions answered by `store`.
    #[must_use]
    pub fn new(store: Arc<RangeStore<NodeGroups>>) -> Self {
        Self(store, Mutex::new(None), Mutex::new(None))
    }
}

impl Roots for RootsOver {
    fn in_map(&self, group: u64) -> Option<bool> {
        self.0.map_holds(group).ok()
    }

    fn pending(&self, parent: u64, group: u64) -> Option<bool> {
        let state = self.0.range_of(parent).ok()?;
        Some(state.pending.is_some_and(|p| p.child == group))
    }

    fn in_map_recent(&self, group: u64) -> Option<bool> {
        // One read at a time: whoever waits takes the answer of the one
        // ahead of it.
        let mut held = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, ids)) = held.as_ref()
            && at.elapsed() < RECENT
        {
            return Some(ids.contains(&group));
        }
        let ids = self.0.map_ids().ok()?;
        let answer = ids.contains(&group);
        *held = Some((Instant::now(), ids));
        Some(answer)
    }

    fn pool_recent(&self) -> Option<Option<super::pool::Pool>> {
        let mut held = self.2.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, pool)) = held.as_ref()
            && at.elapsed() < RECENT
        {
            return Some(pool.clone());
        }
        let ask = oss_state::wire::Request::Query(oss_state::command::Query::Get {
            key: super::pool::POOL_KEY.to_owned(),
        });
        let pool = match oss_state::ranges::Groups::exchange(
            self.0.groups(),
            oss_state::ranges::ROOT,
            &ask,
        )? {
            oss_state::Reply::Value(Some((_, bytes))) => super::pool::parse(&bytes),
            oss_state::Reply::Value(None) => None,
            _ => return None,
        };
        *held = Some((Instant::now(), pool.clone()));
        Some(pool)
    }
}

/// The root's answers, and the groups refused lately.
#[derive(Default)]
pub struct Verify {
    roots: RwLock<Option<Arc<dyn Roots>>>,
    denied: Mutex<HashMap<u64, (Instant, Duration)>>,
    // Frames about unverified groups a sender may still send: tokens and
    // when they were counted.
    buckets: Mutex<HashMap<String, (u32, Instant)>>,
}

/// A sender's burst of unverified frames, and the pause that earns one back.
const BURST: u32 = 8;
const REFILL: Duration = Duration::from_secs(1);

impl Verify {
    fn roots(&self) -> Option<Arc<dyn Roots>> {
        self.roots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    // Whether `sender` may be looked into now: eight at once, then one a
    // second. Senders are signed cluster nodes (configured or in the pool),
    // so the table is bounded by the cluster.
    fn allow(&self, sender: &str) -> bool {
        let mut map = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if map.len() >= MAX_DENIED && !map.contains_key(sender) {
            // Full buckets are forgotten first: a sender that comes back
            // starts full anyway.
            map.retain(|_, (tokens, _)| *tokens < BURST);
            if map.len() >= MAX_DENIED {
                return false;
            }
        }
        let (tokens, at) = map.entry(sender.to_owned()).or_insert((BURST, now));
        let earned = u32::try_from(
            now.saturating_duration_since(*at)
                .as_millis()
                .checked_div(REFILL.as_millis())
                .unwrap_or(0),
        )
        .unwrap_or(u32::MAX);
        if earned > 0 {
            *tokens = tokens.saturating_add(earned).min(BURST);
            *at = at.checked_add(REFILL.saturating_mul(earned)).unwrap_or(now);
        }
        if *tokens == 0 {
            return false;
        }
        *tokens = tokens.saturating_sub(1);
        true
    }

    fn denied(&self, group: u64) -> bool {
        self.denied
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&group)
            .is_some_and(|(until, _)| Instant::now() < *until)
    }

    fn deny(&self, group: u64) {
        let mut map = self.denied.lock().unwrap_or_else(PoisonError::into_inner);
        if map.len() >= MAX_DENIED {
            // Lapsed refusals go first, then the one that lapses soonest.
            let now = Instant::now();
            map.retain(|_, (until, _)| *until > now);
            if map.len() >= MAX_DENIED
                && let Some(soonest) = map.iter().min_by_key(|(_, (u, _))| *u).map(|(g, _)| *g)
            {
                map.remove(&soonest);
            }
        }
        let wait = map.get(&group).map_or(FIRST_DENIAL, |(_, w)| {
            w.saturating_mul(2).min(LONGEST_DENIAL)
        });
        let until = Instant::now()
            .checked_add(wait)
            .unwrap_or_else(Instant::now);
        map.insert(group, (until, wait));
    }
}

impl ChildStarter {
    /// Lets unknown groups and reopened children be checked against `roots`.
    pub fn set_roots(&self, roots: Arc<dyn Roots>) {
        *self
            .verify
            .roots
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(roots);
    }

    /// Checks the children reopened from disk: one the root never named and
    /// no pending split claims is dropped (its marker kept, so its id is
    /// never started again).
    pub fn reconcile(&self, ids: Vec<u64>) {
        let mut misses: HashMap<u64, u32> = ids
            .into_iter()
            .filter(|g| *g != BOOT_GROUP && *g != FIRST_RANGE)
            .map(|g| (g, 0))
            .collect();
        if misses.is_empty() || self.verify.roots().is_none() {
            return;
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let _ = thread::Builder::new()
            .name("state-reconcile".to_owned())
            .spawn(move || {
                for _ in 0..RECONCILE_PASSES {
                    if misses.is_empty() || me.stopped.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    let Some(roots) = me.verify.roots() else {
                        return;
                    };
                    for id in misses.keys().copied().collect::<Vec<_>>() {
                        match check(
                            roots.as_ref(),
                            &me.groups.ids(),
                            id,
                            misses.get(&id).copied().unwrap_or(0),
                        ) {
                            Check::Keep => {
                                misses.remove(&id);
                            }
                            Check::Missed(n) => {
                                misses.insert(id, n);
                            }
                            Check::Drop => {
                                me.drop_group(id, true);
                                misses.remove(&id);
                            }
                            Check::Later => {}
                        }
                    }
                    thread::sleep(RECONCILE_EVERY);
                }
            });
    }
}

// One look at a reopened child: a pending split that names it first, then
// the root's map, so a split that commits between the two reads is never
// taken for an orphan.
fn check(roots: &dyn Roots, held: &[u64], id: u64, misses: u32) -> Check {
    let mut unknown = false;
    for g in held.iter().copied().filter(|g| *g != id) {
        match roots.pending(g, id) {
            Some(true) => return Check::Keep,
            None => unknown = true,
            Some(false) => {}
        }
    }
    if unknown {
        return Check::Later;
    }
    match roots.in_map(id) {
        Some(true) => Check::Keep,
        Some(false) if misses >= 1 => Check::Drop,
        Some(false) => Check::Missed(misses.saturating_add(1)),
        None => Check::Later,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Check {
    Keep,
    Missed(u32),
    Drop,
    Later,
}

/// Groups a node catches up at once ([ADR 0909] P3): a joiner past it is
/// refused and asked again by the leader's next message.
///
/// [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md
const MAX_CATCHING_UP: usize = 2;

impl ChildStarter {
    // Groups this node started lately that have applied nothing yet:
    // joiners still waiting for their first snapshot or entries. One that
    // failed, was removed or waited longer than a leader's patience is not
    // counted, so a joiner nobody serves cannot hold the slots.
    fn catching_up(&self) -> usize {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|r| {
                r.started.elapsed() < super::placement::PATIENCE
                    && r.service.status().applied == 0
                    && !r.service.failed()
                    && !r.service.removed()
            })
            .count()
    }

    // Whether the pool lets `from` bring this node into `group`: it holds
    // `from` and gives this node's name this node's id; `None` when group 1
    // did not answer. Remembers `from` so the joiner talks to it.
    fn vouch(&self, roots: &dyn Roots, group: u64, from: &str) -> Option<bool> {
        let Some(pool) = roots.pool_recent()? else {
            return Some(false);
        };
        let Some(id) = pool.id_of(from) else {
            return Some(false);
        };
        if pool.id_of(&self.settings.node_id) != Some(self.settings.me) {
            return Some(false);
        }
        // ALLOC: one entry a join in progress, at most max_groups.
        self.introduced
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(group, (id, from.to_owned()));
        Some(true)
    }
}

impl Joiner for ChildStarter {
    fn join(&self, group: u64, from: &str) {
        // Only a configured peer or a pool node may ask, for a group not
        // held or dropped, one at a time and while there is room: a node
        // never grows a group on a stranger's say-so.
        let me = self.settings.me;
        let told = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&group)
            .is_some_and(|r| r.contains(&me));
        let configured = self.settings.names.iter().any(|(_, n)| n == from);
        let roots = self.verify.roots();
        if (!told && (roots.is_none() || self.verify.denied(group)))
            || self.groups.get(group).is_some()
            || self.is_dropped(group)
            || (!configured && roots.is_none())
            || ((!told || !configured) && !self.verify.allow(from))
        {
            return;
        }
        {
            let mut joining = self.joining.lock().unwrap_or_else(PoisonError::into_inner);
            if joining.contains(&group)
                || self.groups.len().saturating_add(joining.len()) >= self.settings.max_groups
                || self.catching_up().saturating_add(joining.len()) >= MAX_CATCHING_UP
            {
                return;
            }
            joining.insert(group);
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        // ALLOC: the sender's name, once a join.
        let from = from.to_owned();
        let work = {
            let me = Arc::clone(&me);
            move || {
                // A group no one told this node of must be in the root's map,
                // and a sender outside the configured nodes in the pool, which
                // must give this node its own id.
                let named = told
                    || roots
                        .as_ref()
                        .is_some_and(|r| r.in_map_recent(group) == Some(true));
                let vouched = if configured || !named {
                    Some(true)
                } else {
                    roots
                        .as_ref()
                        .and_then(|r| me.vouch(r.as_ref(), group, &from))
                };
                match (named, vouched) {
                    (true, Some(true)) => {
                        let _ = me.start_as(group, &[], None, true);
                    }
                    // No answer is no verdict: the next message asks again.
                    (true, None) => {}
                    _ => me.verify.deny(group),
                }
                me.introduced
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&group);
                me.joining
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&group);
            }
        };
        if thread::Builder::new()
            .name(format!("state-join-{group}"))
            .spawn(work)
            .is_err()
        {
            me.joining
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&group);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Answers by table: `map` names groups; `pending` is (parent, child).
    struct Fake {
        map: Option<Vec<u64>>,
        pending: Vec<(u64, u64)>,
        parents_down: bool,
    }

    impl Roots for Fake {
        fn in_map(&self, group: u64) -> Option<bool> {
            self.map.as_ref().map(|m| m.contains(&group))
        }

        fn pending(&self, parent: u64, group: u64) -> Option<bool> {
            (!self.parents_down).then(|| self.pending.contains(&(parent, group)))
        }
    }

    fn fake(map: Option<Vec<u64>>, pending: Vec<(u64, u64)>) -> Fake {
        Fake {
            map,
            pending,
            parents_down: false,
        }
    }

    #[test]
    fn a_child_the_root_names_or_a_split_claims_is_kept() {
        let held = [2, 9];
        assert_eq!(
            check(&fake(Some(vec![9]), vec![]), &held, 9, 5),
            Check::Keep
        );
        assert_eq!(
            check(&fake(Some(vec![]), vec![(2, 9)]), &held, 9, 5),
            Check::Keep
        );
    }

    #[test]
    fn an_unnamed_child_is_dropped_only_on_the_second_miss() {
        let held = [2, 9];
        let none = fake(Some(vec![]), vec![]);
        assert_eq!(check(&none, &held, 9, 0), Check::Missed(1));
        assert_eq!(check(&none, &held, 9, 1), Check::Drop);
    }

    #[test]
    fn nothing_is_dropped_while_the_root_or_a_parent_does_not_answer() {
        let held = [2, 9];
        assert_eq!(check(&fake(None, vec![]), &held, 9, 5), Check::Later);
        let mut down = fake(Some(vec![]), vec![]);
        down.parents_down = true;
        assert_eq!(check(&down, &held, 9, 5), Check::Later);
    }

    #[test]
    fn a_sender_gets_a_burst_then_one_a_second_and_others_are_unaffected() {
        let v = Verify::default();
        assert!((0..BURST).all(|_| v.allow("a")));
        assert!(!v.allow("a"));
        assert!(v.allow("b"));
        {
            let mut map = v.buckets.lock().unwrap();
            let (_, at) = map.get_mut("a").unwrap();
            *at = Instant::now() - Duration::from_millis(2500);
        }
        assert!(v.allow("a"));
        assert!(v.allow("a"));
        assert!(!v.allow("a"));
    }

    #[test]
    fn a_flood_of_distinct_refusals_stays_bounded_and_keeps_the_newest() {
        let v = Verify::default();
        for g in 0..u64::try_from(MAX_DENIED).unwrap() * 2 {
            v.deny(g);
        }
        assert!(v.denied.lock().unwrap().len() <= MAX_DENIED);
        let last = u64::try_from(MAX_DENIED).unwrap() * 2 - 1;
        assert!(v.denied(last));
    }
}
