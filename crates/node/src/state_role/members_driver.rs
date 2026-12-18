//! Every group follows the root's configuration ([ADR 0905] addendum): the
//! leader of a data group makes each voter of group 1 a replica of it
//! (learner first, promoted once caught up) and removes the ids group 1
//! removed. Group 1 follows the operator's register of wanted members
//! (`desired`); this thread only copies it. Once group 1 holds a pool
//! (`members/pool`, [ADR 0909]), data groups move to their place in it
//! instead ([`super::placement`]).
//!
//! [ADR 0905]: ../../../../docs/adr/0905-the-state-group-changes-its-members-one-server-at-a-time.md
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use oss_state::command::{Query, Reply};
use oss_state::members::{MAX_MEMBERS, MAX_VOTERS, MemberOp, Members};
use oss_state::ranges::{Groups, ROOT};
use oss_state::wire::Request;
use oss_state::{NodeId, Op};

use super::groups::GroupSet;
use super::node_groups::NodeGroups;
use super::placement::{Planner, Progress, pool_of};
use super::pool::POOL_KEY;
use super::reconcile::Roots;

/// Whether and how often leaders bring their groups to the root's members.
#[derive(Clone, Debug)]
pub struct MemberSettings {
    /// Whether the thread runs at all.
    pub auto: bool,
    /// The pause between passes.
    pub every: Duration,
    /// The platform as the source of the wanted members of group 1; none
    /// leaves them to the operator's register.
    pub platform: Option<super::platform::Platform>,
}

/// Learners a group catches up at once.
const MAX_LEARNERS: usize = 2;

/// What a group's leader knows when it decides.
pub struct Facts<'a> {
    /// Group 1's configuration.
    pub root: &'a Members,
    /// This group's configuration.
    pub group: &'a Members,
    /// A split of this group is pending.
    pub split_pending: bool,
    /// The root's map names this group.
    pub in_map: bool,
    /// This replica's id.
    pub own: NodeId,
}

/// The one change that brings the group a step toward the root's members,
/// if any: promote a caught-up learner the root has as a voter, else add a
/// root voter the group never held, else remove an id the root removed.
/// Nothing while a split is pending or the group is not yet in the map.
#[must_use]
pub fn plan(f: &Facts<'_>) -> Option<MemberOp> {
    if f.split_pending || !f.in_map {
        return None;
    }
    // A step the group would refuse for being full is left out, so the
    // removal that makes room is reached.
    let room_to_promote = f.group.voters.len() < MAX_VOTERS;
    let room_to_add = f.group.voters.len().saturating_add(f.group.learners.len()) < MAX_MEMBERS;
    if room_to_promote && let Some(id) = f.group.learners.iter().find(|i| f.root.voters.contains(i))
    {
        return Some(MemberOp::Promote { id: *id });
    }
    if room_to_add
        && f.group.learners.len() < MAX_LEARNERS
        && let Some((id, node)) = f.root.voters.iter().find_map(|i| {
            let new = !f.group.voters.contains(i)
                && !f.group.ever.contains(i)
                && !f.root.removed.contains(i);
            f.root.names.get(i).filter(|_| new).map(|n| (*i, n.clone()))
        })
    {
        return Some(MemberOp::AddLearner { id, node });
    }
    // Others first: a leader that removes itself hands the group over last.
    f.group
        .voters
        .iter()
        .chain(f.group.learners.iter())
        .filter(|i| f.root.removed.contains(i))
        .min_by_key(|i| **i == f.own)
        .map(|id| MemberOp::Remove { id: *id })
}

/// The thread that runs [`plan`] for every group this node leads.
pub struct MemberDriver {
    stop: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl MemberDriver {
    /// Starts the thread.
    ///
    /// # Errors
    /// The thread could not be spawned.
    pub fn start(
        groups: Arc<GroupSet>,
        client: Arc<NodeGroups>,
        roots: Arc<dyn Roots>,
        own: NodeId,
        settings: MemberSettings,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let join = thread::Builder::new()
            .name("state-members".to_owned())
            .spawn(move || {
                let mut stable = super::platform::Stable::default();
                let mut planner = Planner::default();
                while !flag.load(Ordering::SeqCst) {
                    let grow = settings.platform.as_ref().map(|p| (p, &mut stable));
                    pass(
                        (&groups, &client, roots.as_ref(), own),
                        grow,
                        &mut planner,
                        &flag,
                    );
                    let until = Instant::now()
                        .checked_add(settings.every)
                        .unwrap_or_else(Instant::now);
                    while !flag.load(Ordering::SeqCst) && Instant::now() < until {
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            })?;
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

impl Drop for MemberDriver {
    fn drop(&mut self) {
        self.stop();
    }
}

// A configuration that is settled: `None` for no answer, or while a change
// is appended and not committed (it may yet be taken back).
fn members_of(reply: Reply) -> Option<Members> {
    match reply {
        Reply::Members(bytes) => match bytes.split_first() {
            Some((0, rest)) => Members::decode(rest),
            _ => None,
        },
        _ => None,
    }
}

// Group 1's own step toward the members the operator wants, when this node
// leads it and the register names some. The register is read from the
// leader itself (a confirmed read) and only a settled configuration is
// acted on.
fn root_step(
    groups: &GroupSet,
    own: NodeId,
    wait: Duration,
    grow: Option<(&super::platform::Platform, &mut super::platform::Stable)>,
) {
    let Some(service) = groups.get(ROOT).and_then(|e| e.slot.get()) else {
        return;
    };
    if !service.status().leader {
        // The window is the leader's to watch: start it again on a return.
        if let Some((_, stable)) = grow {
            stable.reset();
        }
        return;
    }
    let ask = Request::Query(Query::Get {
        key: super::desired::DESIRED_KEY.to_owned(),
    });
    let Reply::Value(stored) = service.call(ask, wait) else {
        return;
    };
    let Some(group) = members_of(service.call(Request::Query(Query::Members), wait)) else {
        return;
    };
    let wanted = stored
        .as_ref()
        .and_then(|(_, bytes)| super::desired::parse(bytes));
    // A register that is there and does not parse is left alone.
    if stored.is_some() && wanted.is_none() {
        return;
    }
    if let Some((platform, stable)) = grow {
        grow_register(
            &service,
            wait,
            (platform, stable),
            (&group, stored.as_ref()),
        );
    }
    let Some(wanted) = wanted else {
        return;
    };
    let root = super::desired::target(&wanted, &group);
    let facts = Facts {
        root: &root,
        group: &group,
        split_pending: false,
        in_map: true,
        own,
    };
    if let Some(op) = plan(&facts) {
        let _ = service.call(Request::Op(Op::Member(op)), wait);
    }
}

// Writes the wanted members the platform adds to, when the same additions
// have been listed for the platform's window and the register holds nothing
// the group has not yet reached (an operator's wish is never overwritten).
fn grow_register(
    service: &super::service::Service,
    wait: Duration,
    (platform, stable): (&super::platform::Platform, &mut super::platform::Stable),
    (group, stored): (&Members, Option<&(u64, Vec<u8>)>),
) {
    let names = (platform.view)().unwrap_or_default();
    let mut adds = super::platform::additions(platform, &names, group);
    let wish = stored.and_then(|(_, bytes)| super::desired::parse(bytes));
    if !super::platform::converged(wish.as_deref(), group) {
        adds.clear();
    }
    let adds = stable.settled(adds, platform.stable);
    if adds.is_empty() {
        return;
    }
    let Some(list) = super::platform::register_list(platform, group, &adds) else {
        return;
    };
    // A pool id is the node's id in group 1 too: a list the pool contradicts
    // (or a pool that cannot be read) is not written.
    let ask = Request::Query(Query::Get {
        key: POOL_KEY.to_owned(),
    });
    let Some(pool) = pool_of(Some(service.call(ask, wait))) else {
        return;
    };
    if pool.is_some_and(|p| super::pool::clashes(&p, list.iter().map(|(id, n)| (*id, n.as_str()))))
    {
        return;
    }
    let value = super::desired::encode(&list);
    let Ok(rand) = oss_blob::register::initial_generation() else {
        return;
    };
    let key = super::desired::DESIRED_KEY.to_owned();
    let op = match stored {
        None => Op::Create { key, value, rand },
        Some((expected, _)) => Op::Swap {
            key,
            expected: *expected,
            value,
            rand,
        },
    };
    // A lost race is a conflict: the next pass reads again.
    let _ = service.call(Request::Op(op), wait);
}

// One look at every group this node leads. A failed read of group 1 leaves
// every group as it is.
fn pass(
    (groups, client, roots, own): (&GroupSet, &NodeGroups, &dyn Roots, NodeId),
    grow: Option<(&super::platform::Platform, &mut super::platform::Stable)>,
    planner: &mut Planner,
    stop: &AtomicBool,
) {
    let wait = Duration::from_secs(2);
    root_step(groups, own, wait, grow);
    let mut leading = Vec::new();
    for id in groups.ids().into_iter().filter(|g| *g != ROOT) {
        if let Some(service) = groups.get(id).and_then(|e| e.slot.get())
            && service.status().leader
        {
            leading.push((id, service));
        }
    }
    let led: Vec<u64> = leading.iter().map(|(id, _)| *id).collect();
    planner.keep(&led);
    if leading.is_empty() {
        return;
    }
    let Some(root) = client
        .exchange(ROOT, &Request::Query(Query::Members))
        .and_then(members_of)
    else {
        return;
    };
    let ask = Request::Query(Query::Get {
        key: POOL_KEY.to_owned(),
    });
    let Some(pool) = pool_of(client.exchange(ROOT, &ask)) else {
        return;
    };
    planner.begin(pool);
    for (id, service) in leading {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        // A quiet group is planned from the configuration its replica last
        // reported, and asked (which wakes it) only when there is a step.
        if service.status().quiet
            && let Some(local) = service.members()
            && planner
                .step(
                    id,
                    &Facts {
                        root: &root,
                        group: &local,
                        split_pending: false,
                        in_map: true,
                        own,
                    },
                    None,
                )
                .is_none()
        {
            continue;
        }
        let Some(group) = members_of(service.call(Request::Query(Query::Members), wait)) else {
            continue;
        };
        let mut facts = Facts {
            root: &root,
            group: &group,
            split_pending: false,
            in_map: true,
            own,
        };
        // Nothing to do is the usual case: no more reads then.
        if planner.step(id, &facts, None).is_none() {
            planner.note(id, &group, None);
            continue;
        }
        // Moves need to know how far each peer is.
        let progress = if planner.placing() {
            let Some(p) = Progress::of(service.call(Request::Query(Query::Progress), wait)) else {
                continue;
            };
            Some(p)
        } else {
            None
        };
        planner.note(id, &group, progress.as_ref());
        let Reply::Range(range) = service.call(Request::Query(Query::Range), wait) else {
            continue;
        };
        facts.split_pending = range.pending.is_some();
        facts.in_map = roots.in_map_recent(id) == Some(true);
        if let Some(op) = planner.step(id, &facts, progress.as_ref()) {
            planner.took(&op);
            let (change, member) = match &op {
                MemberOp::AddLearner { id, .. } => ("add_learner", *id),
                MemberOp::Promote { id } => ("promote", *id),
                MemberOp::Remove { id } => ("remove", *id),
                MemberOp::Bootstrap { .. } => ("bootstrap", 0),
            };
            oss_obs::info!(
                "a state group changes its members",
                group = id,
                change = change,
                member = member
            );
            // A refusal (a change in flight, a learner not caught up) is a
            // retry on the next pass.
            let _ = service.call(Request::Op(Op::Member(op)), wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(voters: &[NodeId]) -> Members {
        Members::bootstrap(voters)
    }

    fn named(mut m: Members, id: NodeId) -> Members {
        m.apply(&MemberOp::AddLearner {
            id,
            node: format!("n{id}"),
        })
        .unwrap();
        m.apply(&MemberOp::Promote { id }).unwrap();
        m
    }

    fn facts<'a>(root: &'a Members, group: &'a Members) -> Facts<'a> {
        Facts {
            root,
            group,
            split_pending: false,
            in_map: true,
            own: 1,
        }
    }

    #[test]
    fn a_voter_the_root_gained_is_added_then_promoted_and_nothing_more_is_planned() {
        let root = named(members(&[1, 2, 3]), 4);
        let mut group = members(&[1, 2, 3]);
        let add = plan(&facts(&root, &group));
        assert_eq!(
            add,
            Some(MemberOp::AddLearner {
                id: 4,
                node: "n4".into()
            })
        );
        group.apply(&add.unwrap()).unwrap();
        assert_eq!(
            plan(&facts(&root, &group)),
            Some(MemberOp::Promote { id: 4 })
        );
        group.apply(&MemberOp::Promote { id: 4 }).unwrap();
        assert_eq!(plan(&facts(&root, &group)), None);
    }

    #[test]
    fn an_id_the_root_removed_is_removed_others_first_and_never_re_added() {
        let mut root = named(members(&[1, 2, 3]), 4);
        root.apply(&MemberOp::Remove { id: 1 }).unwrap();
        root.apply(&MemberOp::Remove { id: 2 }).unwrap();
        let group = named(members(&[1, 2, 3]), 4);
        // Replica 1 leads and is itself removed: it removes 2 first.
        assert_eq!(
            plan(&facts(&root, &group)),
            Some(MemberOp::Remove { id: 2 })
        );
        let mut group = group;
        group.apply(&MemberOp::Remove { id: 2 }).unwrap();
        assert_eq!(
            plan(&facts(&root, &group)),
            Some(MemberOp::Remove { id: 1 })
        );
    }

    #[test]
    fn nothing_is_planned_during_a_split_or_before_the_map_names_the_group() {
        let root = named(members(&[1, 2, 3]), 4);
        let group = members(&[1, 2, 3]);
        let mut f = facts(&root, &group);
        f.split_pending = true;
        assert_eq!(plan(&f), None);
        f.split_pending = false;
        f.in_map = false;
        assert_eq!(plan(&f), None);
    }

    #[test]
    fn a_voter_without_a_name_and_an_id_the_group_held_are_not_added() {
        // Bootstrap voters of the root have no names; a data group that
        // lacks one never learned it by name.
        let root = members(&[1, 2, 3]);
        let group = members(&[1, 2]);
        assert_eq!(plan(&facts(&root, &group)), None);
        let root = named(members(&[1, 2, 3]), 4);
        let mut group = named(members(&[1, 2, 3]), 4);
        group.apply(&MemberOp::Remove { id: 4 }).unwrap();
        assert_eq!(plan(&facts(&root, &group)), None, "ids are never reused");
    }

    #[test]
    fn a_full_group_removes_before_it_promotes_or_adds() {
        // Seven voters, one of them removed by the root, a new root voter
        // waiting as a learner: the removal makes the room.
        let mut root = members(&[1, 2, 3, 4, 5, 6, 7]);
        root.apply(&MemberOp::Remove { id: 7 }).unwrap();
        let root = named(root, 8);
        let mut group = members(&[1, 2, 3, 4, 5, 6, 7]);
        group
            .apply(&MemberOp::AddLearner {
                id: 8,
                node: "n8".into(),
            })
            .unwrap();
        assert_eq!(
            plan(&facts(&root, &group)),
            Some(MemberOp::Remove { id: 7 })
        );
        group.apply(&MemberOp::Remove { id: 7 }).unwrap();
        assert_eq!(
            plan(&facts(&root, &group)),
            Some(MemberOp::Promote { id: 8 })
        );
    }
}
