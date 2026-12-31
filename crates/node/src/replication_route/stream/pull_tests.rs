use oss_meta::{NOT_A_MEMBER, RestoreError, Seen};
use oss_transport::actions::leader_poll::{Asked, LeaderPollResponse, Member};

use super::{Found, Pulled, UNREACHED_MILLIS, Unreached, ask};

const D1: [u8; 16] = [1; 16];
const D2: [u8; 16] = [2; 16];

fn seen(leader: Option<[u8; 16]>, follower: bool) -> Seen {
    Seen {
        leader,
        follower: follower.then_some((1, 1)),
        generation: None,
    }
}

#[test]
fn an_ask_names_each_leader_once_with_the_digest_every_follow_of_it_saw() {
    let follows = [
        ("Lu1", seen(Some(D1), true)),
        // The follower not seen: its step reads on, so no digest.
        ("Lu2", seen(Some(D1), false)),
        // Two follows of one leader that saw one commit.
        ("Lu3", seen(Some(D2), true)),
        ("Lu3", seen(Some(D2), true)),
        // Two follows of one leader that saw different commits.
        ("Lu4", seen(Some(D1), true)),
        ("Lu4", seen(Some(D2), true)),
        ("Lu5", seen(None, true)),
        ("Lu6", seen(Some(D1), true)),
        ("Lu6", seen(Some(D1), false)),
    ];
    let request = ask(("lead", "b1"), follows.iter().map(|(u, s)| (*u, s)));
    assert_eq!((&*request.alias, &*request.bucket), ("lead", "b1"));
    assert_eq!(request.min_generation, 0, "nothing was stepped from a read");
    let asked = |uuid: &str, seen: Option<[u8; 16]>| Asked {
        uuid: uuid.to_owned(),
        seen,
    };
    assert_eq!(
        request.members,
        [
            asked("Lu1", Some(D1)),
            asked("Lu2", None),
            asked("Lu3", Some(D2)),
            asked("Lu4", None),
            asked("Lu5", None),
            asked("Lu6", None),
        ]
    );
}

#[test]
fn a_pull_says_what_a_read_here_would_find() {
    let answer = LeaderPollResponse::Changed {
        generation: 7,
        members: vec![
            ("Lu1".to_owned(), Member::Commit(b"c".to_vec())),
            ("Lu2".to_owned(), Member::NoCommit),
        ],
    };
    let pulled = Pulled::of_answer(answer, 7).unwrap();
    assert!(
        matches!(pulled.of("Lu1"), Found::Commit(Ok(Some((c, 7)))) if c == b"c"),
        "{:?}",
        pulled.of("Lu1")
    );
    assert!(matches!(pulled.of("Lu2"), Found::Commit(Ok(None))));
    assert!(matches!(pulled.of("Lu9"), Found::Unchanged));
}

#[test]
fn an_answer_that_cannot_stand_for_a_read_sends_the_node_to_read() {
    assert!(Pulled::of_answer(LeaderPollResponse::ReadYourself("full".to_owned()), 0).is_none());
    let unreadable = LeaderPollResponse::Changed {
        generation: 1,
        members: vec![
            ("Lu1".to_owned(), Member::NoCommit),
            ("Lu2".to_owned(), Member::Unreadable("bad".to_owned())),
        ],
    };
    assert!(Pulled::of_answer(unreadable, 0).is_none());
    // A member gone is confirmed by a read here before its follow fails.
    let gone = LeaderPollResponse::Changed {
        generation: 1,
        members: vec![("Lu3".to_owned(), Member::NotAMember)],
    };
    assert!(Pulled::of_answer(gone, 0).is_none());
    // An answer from a read older than one a step here was made from.
    let old = || LeaderPollResponse::Changed {
        generation: 4,
        members: vec![("Lu1".to_owned(), Member::NoCommit)],
    };
    assert!(Pulled::of_answer(old(), 5).is_none());
    assert!(Pulled::of_answer(old(), 4).is_some());
}

#[test]
fn an_ask_carries_the_newest_generation_any_follow_was_stepped_from() {
    let at = |generation| Seen {
        generation,
        ..seen(Some(D1), true)
    };
    let follows = [
        ("Lu1", at(Some(3))),
        ("Lu2", at(Some(9))),
        ("Lu3", at(None)),
    ];
    let request = ask(("lead", "b1"), follows.iter().map(|(u, s)| (*u, s)));
    assert_eq!(request.min_generation, 9);
}

#[test]
fn a_poller_not_reached_is_not_asked_again_for_a_while() {
    let unreached = Unreached::default();
    assert!(!unreached.holds("n2", 0));
    unreached.mark("n2", 100);
    assert!(unreached.holds("n2", 100));
    assert!(unreached.holds("n2", 100 + UNREACHED_MILLIS - 1));
    assert!(!unreached.holds("n2", 100 + UNREACHED_MILLIS));
    assert!(!unreached.holds("n3", 100));
}

#[test]
fn a_member_never_kept_as_gone_or_unreadable_would_fail_as_gone() {
    // Only reachable if an answer with one were kept: say gone, never unchanged.
    let pulled = Pulled {
        generation: 1,
        moved: [("Lu1".to_owned(), Member::Unreadable("x".to_owned()))]
            .into_iter()
            .collect(),
    };
    assert!(matches!(
        pulled.of("Lu1"),
        Found::Commit(Err(RestoreError::Unsupported(why))) if why == NOT_A_MEMBER
    ));
}

#[test]
fn a_busy_poller_s_answer_is_told_from_other_noes() {
    use oss_transport::actions::leader_poll::LeaderPollResponse;
    let busy = LeaderPollResponse::ReadYourself(super::super::poller::BUSY.to_owned());
    assert!(super::busy(&busy));
    let other = LeaderPollResponse::ReadYourself("the poller holds its most buckets".to_owned());
    assert!(!super::busy(&other));
}
