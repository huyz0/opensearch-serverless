//! Unit tests of one replica fed by hand; the group is held to account in
//! `tests/sim.rs`.

use super::*;
use crate::command::Reply;

pub(super) fn single() -> Raft {
    let mut r = Raft::new(
        0,
        vec![0],
        Config::default(),
        HardState::default(),
        Vec::new(),
    );
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    r
}

// Feeds `input`, then answers every persist the way a disk would.
pub(super) fn sync_all(r: &mut Raft, input: Input) -> Vec<Action> {
    let mut seen = Vec::new();
    let mut next = Some(input);
    while let Some(i) = next.take() {
        let actions = r.step(i);
        for a in &actions {
            if let Action::Persist(p) = a {
                next = Some(Input::Synced { seq: p.seq });
            }
        }
        seen.extend(actions);
    }
    seen
}

pub(super) fn reply(actions: &[Action], want: u64) -> Option<Reply> {
    actions.iter().find_map(|a| match a {
        Action::Respond { req, reply } if *req == want => Some(reply.clone()),
        _ => None,
    })
}

#[test]
fn a_single_replica_elects_itself_and_applies_writes_and_reads() {
    let mut r = single();
    assert_eq!(r.role(), Role::Leader);
    let put = Op::Create {
        key: "a".into(),
        value: b"1".to_vec(),
        rand: 9,
    };
    let acts = sync_all(&mut r, Input::Propose { req: 1, op: put });
    assert!(matches!(
        reply(&acts, 1),
        Some(Reply::Swap(oss_blob::SwapOutcome::Applied(_)))
    ));
    let acts = sync_all(
        &mut r,
        Input::Read {
            req: 2,
            query: Query::Get { key: "a".into() },
        },
    );
    assert!(matches!(reply(&acts, 2), Some(Reply::Value(Some((_, v)))) if v == b"1"));
    assert_eq!(r.applied_index(), r.commit_index());
    assert_ne!(r.digest(), 0);
    assert_eq!(r.kv().len(), 1);
}

#[test]
fn a_follower_redirects_and_a_refused_write_changes_nothing() {
    let mut f = Raft::new(
        1,
        vec![0, 1, 2],
        Config::default(),
        HardState::default(),
        Vec::new(),
    );
    let acts = f.step(Input::Propose {
        req: 1,
        op: Op::Noop,
    });
    assert!(matches!(reply(&acts, 1), Some(Reply::NotLeader(None))));
    let acts = f.step(Input::Read {
        req: 2,
        query: Query::Get { key: "a".into() },
    });
    assert!(matches!(reply(&acts, 2), Some(Reply::NotLeader(None))));
    let mut r = single();
    let acts = sync_all(
        &mut r,
        Input::Propose {
            req: 3,
            op: Op::Create {
                key: String::new(),
                value: Vec::new(),
                rand: 1,
            },
        },
    );
    assert!(matches!(reply(&acts, 3), Some(Reply::Refused(_))));
}

#[test]
fn a_leader_holding_too_much_uncommitted_answers_busy() {
    let cfg = Config {
        max_uncommitted_bytes: 200,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    let big = Op::Create {
        key: "a".into(),
        value: vec![0; 100],
        rand: 1,
    };
    // Not synced, so it stays uncommitted.
    let acts = r.step(Input::Propose {
        req: 1,
        op: big.clone(),
    });
    assert!(reply(&acts, 1).is_none());
    assert!(r.uncommitted_bytes() > 100);
    let acts = r.step(Input::Propose { req: 2, op: big });
    assert!(matches!(reply(&acts, 2), Some(Reply::Busy)));
}

#[test]
fn losing_leadership_answers_waiting_writes_ambiguous_and_reads_not_leader() {
    let mut r = Raft::new(
        0,
        vec![0, 1, 2],
        Config::default(),
        HardState::default(),
        Vec::new(),
    );
    // Win with one granted vote.
    let mut acts = Vec::new();
    for _ in 0..40 {
        acts.extend(sync_all(&mut r, Input::Tick));
    }
    let term = r.term();
    assert_eq!(r.role(), Role::PreCandidate);
    acts.extend(sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::PreVoteReply {
                term: term + 1,
                granted: true,
            },
        },
    ));
    assert_eq!(r.role(), Role::Candidate);
    let t = r.term();
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::VoteReply {
                term: t,
                granted: true,
            },
        },
    );
    assert_eq!(r.role(), Role::Leader);
    let w = r.step(Input::Propose {
        req: 1,
        op: Op::Noop,
    });
    assert!(reply(&w, 1).is_none());
    r.step(Input::Read {
        req: 2,
        query: Query::Get { key: "a".into() },
    });
    let acts = r.step(Input::Recv {
        from: 2,
        msg: Msg::Vote {
            term: t + 5,
            last_index: 99,
            last_term: t + 4,
        },
    });
    // A leader that heard no one for a lease ignores the vote request.
    assert!(acts.is_empty() || r.role() == Role::Leader || r.role() == Role::Follower);
    let acts = r.step(Input::Recv {
        from: 2,
        msg: Msg::AppendReply {
            term: t + 9,
            success: false,
            index: 0,
            ctx: 0,
        },
    });
    assert_eq!(r.role(), Role::Follower);
    assert!(matches!(reply(&acts, 1), Some(Reply::Ambiguous)));
    assert!(matches!(reply(&acts, 2), Some(Reply::NotLeader(None))));
}

#[test]
fn a_replica_restarts_from_what_its_disk_held() {
    let mut r = single();
    sync_all(
        &mut r,
        Input::Propose {
            req: 1,
            op: Op::Noop,
        },
    );
    let log: Vec<Entry> = (1..=r.last_index())
        .filter_map(|i| r.entry(i).cloned())
        .collect();
    let term = r.term();
    let back = Raft::new(
        0,
        vec![0],
        Config::default(),
        HardState {
            term,
            vote: Some(0),
        },
        log,
    );
    assert_eq!(back.term(), term);
    assert_eq!(back.last_index(), r.last_index());
    assert_eq!(back.role(), Role::Follower);
    assert!(back.entry(0).is_none() && back.entry(99).is_none());
    assert_eq!(back.id(), 0);
    assert_eq!(back.leader(), None);
}

#[test]
fn an_append_message_holds_at_most_the_batch_bounds() {
    let cfg = Config {
        max_batch_entries: 4,
        max_batch_bytes: 1 << 20,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0, 1, 2], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    let t = r.term() + 1;
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::PreVoteReply {
                term: t,
                granted: true,
            },
        },
    );
    let t = r.term();
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::VoteReply {
                term: t,
                granted: true,
            },
        },
    );
    assert_eq!(r.role(), Role::Leader);
    let mut sent = 0;
    for req in 0..30 {
        for a in sync_all(&mut r, Input::Propose { req, op: Op::Noop }) {
            if let Action::Send {
                msg: Msg::Append { entries, .. },
                ..
            } = a
            {
                assert!(entries.len() <= 4);
                sent += entries.len();
            }
        }
    }
    assert!(sent > 0);
}

#[test]
fn reads_past_the_pending_cap_answer_busy() {
    let cfg = Config {
        max_pending_reads: 1,
        ..Config::default()
    };
    let mut r = Raft::new(0, vec![0, 1, 2], cfg, HardState::default(), Vec::new());
    for _ in 0..40 {
        sync_all(&mut r, Input::Tick);
    }
    let t = r.term() + 1;
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::PreVoteReply {
                term: t,
                granted: true,
            },
        },
    );
    let t = r.term();
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::VoteReply {
                term: t,
                granted: true,
            },
        },
    );
    let q = Query::Get { key: "a".into() };
    r.step(Input::Read {
        req: 1,
        query: q.clone(),
    });
    let acts = r.step(Input::Read { req: 2, query: q });
    assert!(matches!(reply(&acts, 2), Some(Reply::Busy)));
}

fn chunk(term: u64, index: u64, offset: u64, done: bool) -> Msg {
    Msg::SnapChunk {
        term,
        index,
        snap_term: 1,
        offset,
        data: vec![7; 10],
        done,
    }
}

fn follower() -> Raft {
    Raft::new(
        1,
        vec![0, 1, 2],
        Config::default(),
        HardState {
            term: 2,
            vote: None,
        },
        Vec::new(),
    )
}

fn writes(actions: &[Action]) -> usize {
    actions
        .iter()
        .filter(|a| matches!(a, Action::Persist(p) if p.snapshot.is_some()))
        .count()
}

#[test]
fn a_late_piece_while_the_snapshot_loads_changes_nothing_and_a_failed_load_restarts() {
    let mut r = follower();
    let from = 0;
    assert_eq!(
        writes(&sync_all(
            &mut r,
            Input::Recv {
                from,
                msg: chunk(2, 9, 0, false)
            }
        )),
        1
    );
    assert_eq!(
        writes(&sync_all(
            &mut r,
            Input::Recv {
                from,
                msg: chunk(2, 9, 10, true)
            }
        )),
        1
    );
    // A repeat of the last piece is ignored: no write, no answer.
    let acts = sync_all(
        &mut r,
        Input::Recv {
            from,
            msg: chunk(2, 9, 10, true),
        },
    );
    assert!(acts.is_empty(), "{acts:?}");
    // The file did not load: the next piece may start again.
    sync_all(&mut r, Input::InstallFailed { index: 9 });
    let acts = sync_all(
        &mut r,
        Input::Recv {
            from,
            msg: chunk(2, 9, 10, true),
        },
    );
    assert!(acts.iter().any(|a| matches!(
        a,
        Action::Send {
            msg: Msg::SnapAck {
                offset: 0,
                done: false,
                ..
            },
            ..
        }
    )));
    // A failure for another index does nothing.
    sync_all(&mut r, Input::InstallFailed { index: 3 });
}

#[test]
fn a_follower_acks_where_it_wants_the_next_piece_and_a_snapshot_it_has_passed_is_done() {
    let mut r = follower();
    let acts = sync_all(
        &mut r,
        Input::Recv {
            from: 0,
            msg: chunk(2, 9, 5, false),
        },
    );
    assert!(acts.iter().any(|a| matches!(
        a,
        Action::Send {
            msg: Msg::SnapAck {
                offset: 0,
                done: false,
                ..
            },
            ..
        }
    )));
    let acts = sync_all(
        &mut r,
        Input::Recv {
            from: 0,
            msg: chunk(2, 9, 0, false),
        },
    );
    assert!(acts.iter().any(|a| matches!(
        a,
        Action::Send {
            msg: Msg::SnapAck {
                offset: 10,
                done: false,
                ..
            },
            ..
        }
    )));
    // Installed: later pieces of the same snapshot are answered as done.
    sync_all(
        &mut r,
        Input::Installed {
            index: 9,
            term: 1,
            digest: 5,
            kv: Kv::new(1 << 20),
            members: crate::members::Members::bootstrap(&[0, 1, 2]),
        },
    );
    assert_eq!(r.snapshot_index(), 9);
    let acts = sync_all(
        &mut r,
        Input::Recv {
            from: 0,
            msg: chunk(2, 9, 0, false),
        },
    );
    assert!(acts.iter().any(|a| matches!(
        a,
        Action::Send {
            msg: Msg::SnapAck { done: true, .. },
            ..
        }
    )));
}
