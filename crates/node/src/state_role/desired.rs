//! The members the operator wants group 1 to have ([ADR 0905] addendum): a
//! register of group 1 holding `id=node` pairs. Group 1's leader brings the
//! group to it one single-server step at a time with the same `plan` the
//! data groups use, so a change never skips a step (learner, caught up,
//! promoted; removals last, the leader itself the very last) and nothing
//! changes without the register naming it: absence or a slow node removes
//! no one.
//!
//! [ADR 0905]: ../../../../docs/adr/0905-the-state-group-changes-its-members-one-server-at-a-time.md

use oss_state::NodeId;
use oss_state::members::{MAX_VOTERS, Members};

/// The register in group 1 that holds the wanted members.
pub const DESIRED_KEY: &str = "members/desired";

/// The wanted voters from a register's bytes: `1=node-a,2=node-b`, ids
/// not repeated, names not empty, at most seven.
#[must_use]
pub fn parse(bytes: &[u8]) -> Option<Vec<(NodeId, String)>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut list: Vec<(NodeId, String)> = Vec::new();
    for part in text.split(',') {
        let (id, name) = part.split_once('=')?;
        let id: NodeId = id.trim().parse().ok()?;
        let name = name.trim();
        if name.is_empty()
            || name.len() > 255
            || list.len() >= MAX_VOTERS
            || list.iter().any(|(i, _)| *i == id)
        {
            return None;
        }
        list.push((id, name.to_owned()));
    }
    (!list.is_empty() && list.len() <= MAX_VOTERS).then_some(list)
}

/// The register's bytes for `list`.
#[must_use]
pub fn encode(list: &[(NodeId, String)]) -> Vec<u8> {
    list.iter()
        .map(|(id, name)| format!("{id}={name}"))
        .collect::<Vec<_>>()
        .join(",")
        .into_bytes()
}

/// The configuration [`super::members_driver::plan`] should bring `group`
/// to: the wanted voters, and as removed every member that is not wanted,
/// but only once every wanted voter is already a voter of `group`.
#[must_use]
pub fn target(wanted: &[(NodeId, String)], group: &Members) -> Members {
    let mut root = Members::default();
    for (id, name) in wanted {
        root.voters.insert(*id);
        root.names.insert(*id, name.clone());
    }
    // A full group (seven voters) cannot promote the missing one until a
    // member it does not want leaves, so it may remove then.
    let full = group.voters.len() >= MAX_VOTERS;
    if full || root.voters.iter().all(|i| group.voters.contains(i)) {
        root.removed = group
            .voters
            .iter()
            .chain(group.learners.iter())
            .filter(|i| !root.voters.contains(i))
            .copied()
            .collect();
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_role::members_driver::{Facts, plan};
    use oss_state::members::MemberOp;

    fn w(ids: &[NodeId]) -> Vec<(NodeId, String)> {
        ids.iter().map(|i| (*i, format!("n{i}"))).collect()
    }

    fn step(group: &mut Members, wanted: &[(NodeId, String)], own: NodeId) -> Option<MemberOp> {
        let root = target(wanted, group);
        let op = plan(&Facts {
            root: &root,
            group,
            split_pending: false,
            in_map: true,
            own,
        })?;
        group.apply(&op).expect("a planned step applies");
        Some(op)
    }

    #[test]
    fn the_register_round_trips_and_refuses_bad_lists() {
        let l = w(&[1, 2, 3]);
        assert_eq!(parse(&encode(&l)), Some(l));
        for bad in ["", "1=a,1=b", "1=", "x=a", "1=a,,2=b", "1,2"] {
            assert_eq!(parse(bad.as_bytes()), None, "{bad}");
        }
        let eight: Vec<_> = (1..=8).map(|i| format!("{i}=n")).collect();
        assert_eq!(parse(eight.join(",").as_bytes()), None);
    }

    #[test]
    fn a_replacement_adds_and_promotes_before_it_removes_and_the_leader_goes_last() {
        let mut group = Members::bootstrap(&[1, 2, 3]);
        let wanted = w(&[2, 3, 4]);
        let mut ops = Vec::new();
        while let Some(op) = step(&mut group, &wanted, 1) {
            ops.push(op);
            assert!(ops.len() < 10);
        }
        assert_eq!(
            ops,
            vec![
                MemberOp::AddLearner {
                    id: 4,
                    node: "n4".into()
                },
                MemberOp::Promote { id: 4 },
                MemberOp::Remove { id: 1 },
            ]
        );
        assert_eq!(
            group.voters.iter().copied().collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
    }

    #[test]
    fn nothing_is_removed_while_a_wanted_voter_is_not_yet_one() {
        // Wanted 4 cannot be added (a full group): no removal either.
        let mut group = Members::bootstrap(&[1, 2, 3]);
        let root = target(&w(&[1, 2, 4]), &group);
        assert!(root.removed.is_empty());
        // A group that already is the wanted set plans nothing.
        assert_eq!(step(&mut group, &w(&[1, 2, 3]), 1), None);
    }

    #[test]
    fn a_full_group_swaps_one_voter_to_the_end() {
        let mut group = Members::bootstrap(&[1, 2, 3, 4, 5, 6, 7]);
        let wanted = w(&[1, 2, 3, 4, 5, 6, 8]);
        let mut ops = Vec::new();
        while let Some(op) = step(&mut group, &wanted, 1) {
            ops.push(op);
            assert!(ops.len() < 10, "{ops:?}");
        }
        assert_eq!(
            group.voters.iter().copied().collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6, 8]
        );
        assert!(group.learners.is_empty());
    }

    #[test]
    fn a_wanted_id_the_group_once_removed_is_not_added_again() {
        let mut group = Members::bootstrap(&[1, 2, 3]);
        group.apply(&MemberOp::Remove { id: 3 }).expect("remove");
        assert_eq!(step(&mut group, &w(&[1, 2, 3]), 1), None);
    }
}
