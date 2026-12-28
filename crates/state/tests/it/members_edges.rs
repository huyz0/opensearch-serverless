//! The configuration's own rules, one change at a time (docs/specs/ebs-state-role
//! AC-28): what each member operation refuses, and the bytes of a snapshot's
//! configuration.

use oss_state::members::{MAX_MEMBERS, MAX_NODE_NAME, MAX_VOTERS, MemberOp, Members};

fn add(m: &mut Members, id: u64) -> Result<(), &'static str> {
    m.apply(&MemberOp::AddLearner {
        id,
        node: format!("n{id}"),
    })
}

#[test]
fn a_bootstrap_needs_one_to_seven_voters_and_happens_once() {
    let mut m = Members::default();
    assert!(m.apply(&MemberOp::Bootstrap { voters: vec![] }).is_err());
    let eight: Vec<u64> = (1..=8).collect();
    assert!(m.apply(&MemberOp::Bootstrap { voters: eight }).is_err());
    assert!(m.voters.is_empty(), "a refused bootstrap changes nothing");
    m.apply(&MemberOp::Bootstrap {
        voters: vec![1, 2, 3],
    })
    .unwrap();
    assert_eq!(
        m.apply(&MemberOp::Bootstrap { voters: vec![4] }),
        Err("the group is already configured")
    );
    assert!(m.contains(2) && !m.contains(4));
}

#[test]
fn the_largest_bootstrap_and_the_longest_name_are_taken() {
    let mut m = Members::default();
    let seven: Vec<u64> = (1..=u64::try_from(MAX_VOTERS).unwrap()).collect();
    m.apply(&MemberOp::Bootstrap { voters: seven }).unwrap();
    assert_eq!(m.voters.len(), MAX_VOTERS);
    m.apply(&MemberOp::AddLearner {
        id: 20,
        node: "x".repeat(MAX_NODE_NAME),
    })
    .unwrap();
    assert!(m.learners.contains(&20));
}

#[test]
fn ids_are_never_reused_names_are_bounded_and_the_group_has_a_size_limit() {
    let mut m = Members::bootstrap(&[1, 2, 3]);
    assert_eq!(add(&mut m, 0), Err("an id is never reused"));
    assert_eq!(add(&mut m, 2), Err("an id is never reused"));
    assert!(
        m.apply(&MemberOp::AddLearner {
            id: 9,
            node: String::new()
        })
        .is_err()
    );
    assert!(
        m.apply(&MemberOp::AddLearner {
            id: 9,
            node: "x".repeat(MAX_NODE_NAME + 1)
        })
        .is_err()
    );
    for id in 4..=u64::try_from(MAX_MEMBERS).unwrap() {
        add(&mut m, id).unwrap();
    }
    assert_eq!(add(&mut m, 100), Err("the group is full"));
    // A removed id is not given back either.
    m.apply(&MemberOp::Remove { id: 4 }).unwrap();
    assert_eq!(add(&mut m, 4), Err("an id is never reused"));
}

#[test]
fn only_a_learner_is_promoted_and_never_past_seven_voters() {
    let mut m = Members::bootstrap(&(1..=u64::try_from(MAX_VOTERS).unwrap()).collect::<Vec<_>>());
    assert_eq!(
        m.apply(&MemberOp::Promote { id: 1 }),
        Err("only a learner is promoted")
    );
    add(&mut m, 8).unwrap();
    assert_eq!(
        m.apply(&MemberOp::Promote { id: 8 }),
        Err("the group has the most voters")
    );
    m.apply(&MemberOp::Remove { id: 1 }).unwrap();
    m.apply(&MemberOp::Promote { id: 8 }).unwrap();
    assert!(m.voters.contains(&8) && !m.learners.contains(&8));
}

#[test]
fn the_last_voter_and_a_stranger_are_not_removed_and_a_learner_is() {
    let mut m = Members::bootstrap(&[1]);
    assert_eq!(
        m.apply(&MemberOp::Remove { id: 1 }),
        Err("the last voter is not removed")
    );
    assert_eq!(m.apply(&MemberOp::Remove { id: 5 }), Err("not a member"));
    add(&mut m, 2).unwrap();
    m.apply(&MemberOp::Remove { id: 2 }).unwrap();
    assert!(m.removed.contains(&2) && !m.contains(2) && m.ever.contains(&2));
    assert!(!m.names.contains_key(&2));
}

#[test]
fn a_configuration_survives_its_bytes_and_nothing_else_decodes() {
    let mut m = Members::bootstrap(&[1, 2, 3]);
    add(&mut m, 4).unwrap();
    add(&mut m, 5).unwrap();
    m.apply(&MemberOp::Promote { id: 4 }).unwrap();
    m.apply(&MemberOp::Remove { id: 2 }).unwrap();
    let bytes = m.encode();
    assert_eq!(Members::decode(&bytes), Some(m));
    // Every cut of it, and a trailing byte, is refused.
    for n in 0..bytes.len() {
        assert_eq!(Members::decode(&bytes[..n]), None, "cut at {n}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(Members::decode(&longer), None);
    // A count larger than the bytes that follow is refused.
    let mut huge = bytes;
    huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(Members::decode(&huge), None);
}

#[test]
fn a_configuration_a_group_cannot_hold_does_not_decode() {
    let good = Members::bootstrap(&[1, 2, 3]);
    assert!(good.check() && Members::default().check());
    let bad = |f: &dyn Fn(&mut Members)| {
        let mut m = good.clone();
        f(&mut m);
        assert!(!m.check());
        assert_eq!(Members::decode(&m.encode()), None);
    };
    // A voter that was never added.
    bad(&|m| {
        m.voters.insert(9);
    });
    // A voter that is also a learner, or removed.
    bad(&|m| {
        m.learners.insert(1);
    });
    bad(&|m| {
        m.removed.insert(1);
    });
    // No voter at all, or a name for a stranger.
    bad(&|m| m.voters.clear());
    bad(&|m| {
        m.names.insert(77, "n77".into());
    });
    // Configured, then wiped to nothing but a name.
    let mut m = Members::default();
    m.names.insert(1, "n1".into());
    assert!(!m.check());
    // A learner or a removed id that was never added, an oversize name,
    // too many voters or members, and leftovers with nothing configured.
    bad(&|m| {
        m.ever.clear();
        m.ever.insert(1);
    });
    bad(&|m| {
        m.removed.insert(40);
    });
    bad(&|m| {
        m.names.insert(1, "x".repeat(MAX_NODE_NAME + 1));
    });
    bad(&|m| {
        for id in 4..=8 {
            m.voters.insert(id);
            m.ever.insert(id);
        }
    });
    bad(&|m| {
        for id in 4..=20 {
            m.learners.insert(id);
            m.ever.insert(id);
        }
    });
    let mut m = Members::default();
    m.removed.insert(3);
    assert!(!m.check());
    // What the rules lead to is always readable.
    let mut m = Members::bootstrap(&[1, 2, 3]);
    add(&mut m, 4).unwrap();
    m.apply(&MemberOp::Promote { id: 4 }).unwrap();
    m.apply(&MemberOp::Remove { id: 1 }).unwrap();
    add(&mut m, 5).unwrap();
    assert!(m.check());
    assert_eq!(Members::decode(&m.encode()), Some(m));
}
