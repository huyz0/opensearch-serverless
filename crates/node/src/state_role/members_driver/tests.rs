//! Following group 1's members, step by step.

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
