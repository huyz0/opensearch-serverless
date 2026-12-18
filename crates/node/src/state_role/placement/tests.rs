//! The planner, step by step.

use super::*;
use crate::state_role::pool::parse;

fn members(voters: &[NodeId]) -> Members {
    Members::bootstrap(voters)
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

fn go(
    pool: &Pool,
    id: u64,
    f: &Facts<'_>,
    stuck: &BTreeSet<NodeId>,
    may_add: bool,
) -> Option<MemberOp> {
    let busy = BTreeSet::new();
    let room = Room {
        progress: None,
        stuck,
        busy: &busy,
        may_add,
        gone: &BTreeSet::new(),
    };
    plan_pool(pool, id, f, &room)
}

// Applies steps until none is left, adding freely; the configurations
// passed through, and the last one.
fn walk(pool: &Pool, id: u64, start: Members) -> (Vec<Members>, Members) {
    let root = members(&[1, 2, 3]);
    let mut g = start;
    let mut seen = Vec::new();
    for _ in 0..64 {
        let Some(op) = go(pool, id, &facts(&root, &g), &BTreeSet::new(), true) else {
            return (seen, g);
        };
        g.apply(&op).expect("a step the group takes");
        seen.push(g.clone());
    }
    panic!("no end: {g:?}");
}

fn moving(pool: &Pool) -> u64 {
    (2..500_u64)
        .find(|x| !target(pool, *x, &BTreeSet::new()).iter().all(|t| *t <= 3))
        .unwrap()
}

#[test]
fn a_group_of_seven_comes_to_its_three_by_swaps_never_below_three_voters() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d,5=e,6=f,7=g,8=h,9=i,10=j").unwrap();
    for id in 2..60_u64 {
        let want = target(&pool, id, &BTreeSet::new());
        let (seen, end) = walk(&pool, id, members(&[1, 2, 3, 4, 5, 6, 7]));
        assert!(seen.iter().all(|m| m.voters.len() >= 3), "group {id}");
        let got: BTreeSet<_> = end.voters.iter().copied().collect();
        assert_eq!(got, want.iter().copied().collect(), "group {id}");
        assert!(end.learners.is_empty());
    }
}

#[test]
fn a_group_of_seven_swaps_into_a_target_of_seven_never_below_six() {
    let pool = parse(b"replicas=7,1=a,2=b,3=c,4=d,5=e,6=f,7=g,8=h,9=i").unwrap();
    let mut moved = 0;
    for id in 2..60_u64 {
        let want = target(&pool, id, &BTreeSet::new());
        let (seen, end) = walk(&pool, id, members(&[1, 2, 3, 4, 5, 6, 7]));
        assert!(seen.iter().all(|m| m.voters.len() >= 6), "group {id}");
        let got: BTreeSet<_> = end.voters.iter().copied().collect();
        assert_eq!(got, want.iter().copied().collect(), "group {id}");
        moved += usize::from(!seen.is_empty());
    }
    assert!(moved > 0, "some target differs from the first seven");
}

#[test]
fn a_three_voter_group_moves_one_swap_at_a_time_to_a_disjoint_target() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d,5=e,6=f").unwrap();
    let excluded = [1, 2, 3].into_iter().collect();
    // A group whose target is wholly outside its voters: every move
    // passes through four voters, never five, never two.
    let id = (2..500_u64)
        .find(|g| {
            let t = target(&pool, *g, &BTreeSet::new());
            t == target(&pool, *g, &excluded)
        })
        .expect("a disjoint target");
    let (seen, end) = walk(&pool, id, members(&[1, 2, 3]));
    assert!(seen.iter().all(|m| (3..=4).contains(&m.voters.len())));
    assert_eq!(end.voters.len(), 3);
    assert!(end.voters.iter().all(|v| *v > 3));
}

#[test]
fn no_voter_leaves_when_the_rest_would_lose_a_live_majority() {
    // Five voters, the target {3, 4, 5} with 4 and 5 silent: shedding 1
    // or 2 would leave two live voters of four.
    let pool = parse(b"replicas=3,3=c,4=d,5=e").unwrap();
    let root = members(&[1, 2, 3]);
    let g = members(&[1, 2, 3, 4, 5]);
    let progress = Progress {
        last: 10,
        peers: [
            (2, (10, true)),
            (3, (10, true)),
            (4, (0, false)),
            (5, (0, false)),
        ]
        .into_iter()
        .collect(),
    };
    let none = BTreeSet::new();
    let room = Room {
        progress: Some(&progress),
        stuck: &none,
        busy: &none,
        may_add: true,
        gone: &none,
    };
    assert_eq!(plan_pool(&pool, 9, &facts(&root, &g), &room), None);
    // With 4 heard again, 2 goes first (the leader 1 last).
    let mut heard = progress.clone();
    heard.peers.insert(4, (10, true));
    let room = Room {
        progress: Some(&heard),
        ..room
    };
    assert_eq!(
        plan_pool(&pool, 9, &facts(&root, &g), &room),
        Some(MemberOp::Remove { id: 2 })
    );
}

#[test]
fn a_voter_group_one_removed_leaves_even_at_r_and_a_learner_behind_is_not_promoted() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d").unwrap();
    let mut root = members(&[1, 2, 3, 4]);
    root.apply(&MemberOp::Remove { id: 2 }).unwrap();
    let mut g = members(&[1, 2, 3]);
    assert_eq!(
        go(&pool, 5, &facts(&root, &g), &BTreeSet::new(), true),
        Some(MemberOp::Remove { id: 2 })
    );
    g.apply(&MemberOp::Remove { id: 2 }).unwrap();
    g.apply(&MemberOp::AddLearner {
        id: 4,
        node: "d".into(),
    })
    .unwrap();
    let progress = Progress {
        last: 500,
        peers: [(3, (500, true)), (4, (100, true))].into_iter().collect(),
    };
    let none = BTreeSet::new();
    let room = Room {
        progress: Some(&progress),
        stuck: &none,
        busy: &none,
        may_add: true,
        gone: &none,
    };
    assert_eq!(plan_pool(&pool, 5, &facts(&root, &g), &room), None);
}

#[test]
fn a_stuck_learner_is_given_up_and_the_next_in_the_ranking_is_added() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d,5=e,6=f").unwrap();
    let root = members(&[1, 2, 3]);
    let id = moving(&pool);
    let want = target(&pool, id, &BTreeSet::new());
    let newcomer = *want.iter().find(|t| **t > 3).unwrap();
    let mut g = members(&[1, 2, 3]);
    g.apply(&MemberOp::AddLearner {
        id: newcomer,
        node: "x".into(),
    })
    .unwrap();
    let stuck = [newcomer].into_iter().collect();
    let op = go(&pool, id, &facts(&root, &g), &stuck, true);
    assert_eq!(op, Some(MemberOp::Remove { id: newcomer }));
    g.apply(&op.unwrap()).unwrap();
    // Once removed it is out of the ranking: another node takes its place.
    let next = target(&pool, id, &g.removed);
    assert!(!next.contains(&newcomer));
    let op = go(&pool, id, &facts(&root, &g), &BTreeSet::new(), true);
    assert!(
        matches!(op, Some(MemberOp::AddLearner { id, .. }) if next.contains(&id) && id != newcomer),
        "{op:?}"
    );
}

#[test]
fn adds_wait_their_turn_and_nothing_moves_during_a_split_or_off_the_map() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d,5=e,6=f").unwrap();
    let root = members(&[1, 2, 3]);
    let g = members(&[1, 2, 3]);
    let id = moving(&pool);
    let none = BTreeSet::new();
    let Some(MemberOp::AddLearner { id: new, .. }) = go(&pool, id, &facts(&root, &g), &none, true)
    else {
        panic!("an add");
    };
    assert_eq!(go(&pool, id, &facts(&root, &g), &none, false), None);
    // A node already catching up another group of this node waits.
    let busy = target(&pool, id, &none).into_iter().collect();
    let room = Room {
        progress: None,
        stuck: &none,
        busy: &busy,
        may_add: true,
        gone: &none,
    };
    assert_eq!(
        plan_pool(&pool, id, &facts(&root, &g), &room),
        None,
        "{new} busy"
    );
    let mut f = facts(&root, &g);
    f.split_pending = true;
    assert_eq!(go(&pool, id, &f, &none, true), None);
    f.split_pending = false;
    f.in_map = false;
    assert_eq!(go(&pool, id, &f, &none, true), None);
}

#[test]
fn an_id_group_one_removed_is_not_a_target() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d").unwrap();
    let mut root = members(&[1, 2, 3, 4]);
    root.apply(&MemberOp::Remove { id: 4 }).unwrap();
    for id in 2..100_u64 {
        let g = members(&[1, 2, 3]);
        assert_eq!(
            go(&pool, id, &facts(&root, &g), &BTreeSet::new(), true),
            None,
            "group {id}"
        );
    }
}

#[test]
fn the_planner_gives_up_a_learner_only_after_its_patience_without_progress() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d,5=e,6=f").unwrap();
    let root = members(&[1, 2, 3]);
    let mut p = Planner::default();
    p.begin(Some(pool.clone()));
    assert!(p.placing());
    let g = members(&[1, 2, 3]);
    let id = moving(&pool);
    let op = p.step(id, &facts(&root, &g), None).expect("an add");
    p.took(&op);
    assert_eq!(p.step(id, &facts(&root, &g), None), None, "one add a pass");
    p.begin(Some(pool.clone()));
    let mut g = g;
    g.apply(&op).unwrap();
    let MemberOp::AddLearner { id: learner, .. } = op else {
        panic!("{op:?}");
    };
    let behind = Progress {
        last: 100,
        peers: [(learner, (0, true))].into_iter().collect(),
    };
    p.note(id, &g, Some(&behind));
    // Just added and behind: nothing yet.
    assert_eq!(p.step(id, &facts(&root, &g), Some(&behind)), None);
    // Silent for the whole patience: given up.
    let long_ago = Instant::now().checked_sub(PATIENCE).unwrap();
    p.since.insert((id, learner), (0, long_ago));
    assert_eq!(
        p.step(id, &facts(&root, &g), Some(&behind)),
        Some(MemberOp::Remove { id: learner })
    );
    // Progress restarts the clock.
    let moved = Progress {
        last: 100,
        peers: [(learner, (20, true))].into_iter().collect(),
    };
    p.note(id, &g, Some(&moved));
    assert_eq!(p.step(id, &facts(&root, &g), Some(&moved)), None);
    // Caught up: promoted.
    let done = Progress {
        last: 100,
        peers: [(learner, (100, true))].into_iter().collect(),
    };
    assert_eq!(
        p.step(id, &facts(&root, &g), Some(&done)),
        Some(MemberOp::Promote { id: learner })
    );
    p.keep(&[]);
    assert!(p.since.is_empty());
    p.begin(None);
    assert!(!p.placing());
    assert_eq!(
        p.step(id, &facts(&root, &members(&[1, 2, 3])), None),
        plan(&facts(&root, &members(&[1, 2, 3])))
    );
}

#[test]
fn a_voter_on_a_node_gone_past_the_grace_is_swapped_out_and_a_brief_or_wide_absence_is_not() {
    let pool = parse(b"replicas=3,1=a,2=b,3=c,4=d").unwrap();
    let none = BTreeSet::new();
    let want = target(&pool, 9, &none);
    let group = members(&want);
    let root = members(&[1, 2, 3]);
    let lost = want[0];
    let lost_node = pool.node_of(lost).unwrap().to_owned();
    let gone: BTreeSet<NodeId> = [lost].into();
    let room = |gone| Room {
        progress: None,
        stuck: &none,
        busy: &none,
        may_add: true,
        gone,
    };
    // With the node gone, the group gains a learner on the spare node.
    let step = plan_pool(&pool, 9, &facts(&root, &group), &room(&gone));
    assert!(
        matches!(&step, Some(MemberOp::AddLearner { id, .. }) if !want.contains(id)),
        "{step:?}"
    );
    assert_eq!(
        plan_pool(&pool, 9, &facts(&root, &group), &room(&none)),
        None
    );
    // The planner counts absence only past the grace, only with a fresh
    // view, and not while too many nodes are out.
    let replace = Replace {
        after: Some(Duration::ZERO),
        max_absent: 1,
    };
    let mut planner = Planner::new(replace);
    planner.begin(Some(pool.clone()));
    planner.observe(true, &|n| n != lost_node);
    assert_eq!(planner.gone, gone);
    planner.begin(Some(pool.clone()));
    planner.observe(false, &|n| n != lost_node);
    assert!(planner.gone.is_empty(), "a stale view replaces nobody");
    planner.begin(Some(pool.clone()));
    planner.observe(true, &|n| n == "a");
    assert!(planner.gone.is_empty(), "three out is past the brake");
    let mut patient = Planner::new(Replace {
        after: Some(Duration::from_secs(600)),
        max_absent: 3,
    });
    patient.begin(Some(pool.clone()));
    patient.observe(true, &|n| n != lost_node);
    assert!(patient.gone.is_empty(), "inside the grace");
    let mut never = Planner::new(Replace {
        after: None,
        max_absent: 3,
    });
    never.begin(Some(pool.clone()));
    never.observe(true, &|n| n != lost_node);
    assert!(never.gone.is_empty());
    // Absence counts only while observed: a stale look, or a long break
    // between looks, starts it again.
    let grace = Duration::from_millis(40);
    let mut watched = Planner::new(Replace {
        after: Some(grace),
        max_absent: 3,
    });
    let look = |p: &mut Planner, fresh| {
        p.begin(Some(pool.clone()));
        p.observe(fresh, &|n| n != lost_node);
    };
    look(&mut watched, true);
    std::thread::sleep(grace * 2);
    look(&mut watched, false);
    look(&mut watched, true);
    assert!(watched.gone.is_empty(), "a stale view restarts the count");
    std::thread::sleep(grace * 2);
    look(&mut watched, true);
    assert_eq!(watched.gone, gone, "out past the grace, seen throughout");
    watched.gap = grace;
    std::thread::sleep(grace * 2);
    look(&mut watched, true);
    assert!(watched.gone.is_empty(), "a break between looks restarts it");
}
