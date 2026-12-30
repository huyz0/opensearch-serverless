use oss_meta::{NOT_A_MEMBER, RestoreError, Seen};
use oss_transport::actions::leader_poll::{Asked, LeaderPollResponse, Member};

use super::{Found, Pulled, ask};

const D1: [u8; 16] = [1; 16];
const D2: [u8; 16] = [2; 16];

fn seen(leader: Option<[u8; 16]>, follower: bool) -> Seen {
    Seen {
        leader,
        follower: follower.then_some((1, 1)),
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
            ("Lu3".to_owned(), Member::NotAMember),
        ],
    };
    let pulled = Pulled::of_answer(answer).unwrap();
    assert!(
        matches!(pulled.of("Lu1"), Found::Commit(Ok(Some((c, 7)))) if c == b"c"),
        "{:?}",
        pulled.of("Lu1")
    );
    assert!(matches!(pulled.of("Lu2"), Found::Commit(Ok(None))));
    assert!(matches!(
        pulled.of("Lu3"),
        Found::Commit(Err(RestoreError::Unsupported(why))) if why == NOT_A_MEMBER
    ));
    assert!(matches!(pulled.of("Lu9"), Found::Unchanged));
}

#[test]
fn an_answer_that_cannot_stand_for_a_read_sends_the_node_to_read() {
    assert!(Pulled::of_answer(LeaderPollResponse::ReadYourself("full".to_owned())).is_none());
    let unreadable = LeaderPollResponse::Changed {
        generation: 1,
        members: vec![
            ("Lu1".to_owned(), Member::NoCommit),
            ("Lu2".to_owned(), Member::Unreadable("bad".to_owned())),
        ],
    };
    assert!(Pulled::of_answer(unreadable).is_none());
}
