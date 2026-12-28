//! The wire form of messages, requests and replies (docs/specs/ebs-state-role AC-21).

// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]
use oss_blob::register::SwapOutcome;
use oss_state::sim::rng::Rng;
use oss_state::wire::{
    MAX_WIRE, Request, decode_msg, decode_reply, decode_request, encode_msg, encode_reply,
    encode_request,
};
use oss_state::{Change, Entry, Msg, Op, Query, Reply};

fn ops() -> Vec<Op> {
    vec![
        Op::Noop,
        Op::Create {
            key: "a".into(),
            value: b"v".to_vec(),
            rand: 7,
        },
        Op::Swap {
            key: "bb".into(),
            expected: 3,
            value: vec![1; 300],
            rand: 9,
        },
        Op::Delete {
            key: "c".into(),
            expected: 5,
        },
    ]
}

fn msgs() -> Vec<Msg> {
    let entries = ops()
        .into_iter()
        .enumerate()
        .map(|(i, op)| Entry {
            term: 2,
            index: i as u64 + 1,
            op,
        })
        .collect();
    vec![
        Msg::PreVote {
            term: 1,
            last_index: 2,
            last_term: 3,
        },
        Msg::PreVoteReply {
            term: 4,
            granted: true,
        },
        Msg::Vote {
            term: 5,
            last_index: 6,
            last_term: 7,
        },
        Msg::VoteReply {
            term: 8,
            granted: false,
        },
        Msg::Append {
            term: 9,
            prev_index: 1,
            prev_term: 2,
            entries,
            commit: 3,
            ctx: 4,
        },
        Msg::Append {
            term: 9,
            prev_index: 1,
            prev_term: 2,
            entries: Vec::new(),
            commit: 3,
            ctx: 4,
        },
        Msg::SnapChunk {
            term: 1,
            index: 2,
            snap_term: 3,
            offset: 4,
            data: vec![5; 50],
            done: true,
        },
        Msg::SnapAck {
            term: 1,
            index: 2,
            offset: 3,
            done: false,
        },
        Msg::AppendReply {
            term: 1,
            success: true,
            index: 2,
            ctx: 3,
        },
        Msg::Quiesce { term: 4, index: 9 },
        Msg::Stuck { term: 4 },
        Msg::Ping { term: 4 },
    ]
}

fn requests() -> Vec<Request> {
    let mut v: Vec<Request> = ops().into_iter().map(Request::Op).collect();
    v.push(Request::Query(Query::Get { key: "k".into() }));
    v.push(Request::Query(Query::List {
        prefix: "p/".into(),
        start_after: None,
        max: 10,
    }));
    v.push(Request::Query(Query::List {
        prefix: "p/".into(),
        start_after: Some("p/a".into()),
        max: 1,
    }));
    v.push(Request::Query(Query::Changes {
        after: 7,
        prefix: "p/".into(),
        max: 100,
    }));
    v.push(Request::Query(Query::ListValues {
        prefix: "p/".into(),
        start_after: Some("p/a".into()),
        max_bytes: 4 << 20,
    }));
    v.push(Request::Query(Query::ListValues {
        prefix: String::new(),
        start_after: None,
        max_bytes: 0,
    }));
    v.push(Request::Query(Query::Members));
    v.push(Request::Query(Query::Progress));
    v.push(Request::Query(Query::WritePoint));
    v.push(Request::Query(Query::Watch {
        after: Some(7),
        prefix: "p/".into(),
        max: 100,
        hold_ms: 20_000,
    }));
    v.push(Request::Query(Query::Watch {
        after: None,
        prefix: String::new(),
        max: 1,
        hold_ms: 0,
    }));
    v
}

fn replies() -> Vec<Reply> {
    vec![
        Reply::Done,
        Reply::Swap(SwapOutcome::Applied(5)),
        Reply::Swap(SwapOutcome::Conflict(Some(6))),
        Reply::Swap(SwapOutcome::Conflict(None)),
        Reply::Deleted(true),
        Reply::Value(None),
        Reply::Value(Some((3, b"x".to_vec()))),
        Reply::Page {
            keys: vec![("a".into(), 9), ("b".into(), 10)],
            truncated: true,
        },
        Reply::Page {
            keys: Vec::new(),
            truncated: false,
        },
        Reply::Values {
            entries: vec![("a".into(), 9, b"x".to_vec()), ("b".into(), 1, Vec::new())],
            truncated: true,
        },
        Reply::Values {
            entries: Vec::new(),
            truncated: false,
        },
        Reply::Refused("invalid key"),
        Reply::Refused("state store is full"),
        Reply::NotLeader(Some(2)),
        Reply::NotLeader(None),
        Reply::Busy,
        Reply::Ambiguous,
        Reply::TooOld,
        Reply::Changes {
            events: vec![
                Change {
                    index: 4,
                    key: "a".into(),
                    generation: Some(9),
                },
                Change {
                    index: 6,
                    key: "b".into(),
                    generation: None,
                },
            ],
            token: 6,
        },
        Reply::Changes {
            events: Vec::new(),
            token: 12,
        },
        Reply::Progress {
            last: 9,
            peers: vec![(2, 9, true), (3, 4, false)],
        },
        Reply::Progress {
            last: 0,
            peers: Vec::new(),
        },
        Reply::Watched {
            events: vec![Change {
                index: 4,
                key: "a".into(),
                generation: Some(9),
            }],
            token: 4,
            more: true,
        },
        Reply::Watched {
            events: Vec::new(),
            token: 12,
            more: false,
        },
    ]
}

#[test]
fn everything_round_trips_and_no_prefix_or_extension_decodes() {
    for m in msgs() {
        let mut b = Vec::new();
        encode_msg(&m, &mut b);
        assert_eq!(decode_msg(&b), Some(m.clone()));
        for n in 0..b.len() {
            assert_eq!(decode_msg(&b[..n]), None, "{m:?} cut at {n}");
        }
        b.push(0);
        assert_eq!(decode_msg(&b), None);
    }
    for r in requests() {
        let mut b = Vec::new();
        encode_request(&r, &mut b);
        assert_eq!(decode_request(&b), Some(r.clone()));
        for n in 0..b.len() {
            assert_eq!(decode_request(&b[..n]), None, "{r:?} cut at {n}");
        }
    }
    for r in replies() {
        let mut b = Vec::new();
        encode_reply(&r, &mut b);
        assert_eq!(decode_reply(&b), Some(r.clone()));
        for n in 0..b.len() {
            assert_eq!(decode_reply(&b[..n]), None, "{r:?} cut at {n}");
        }
    }
}

#[test]
fn an_unknown_refusal_reads_as_a_plain_refusal_and_bad_bytes_are_none() {
    let mut b = Vec::new();
    encode_reply(&Reply::Refused("something new"), &mut b);
    assert_eq!(decode_reply(&b), Some(Reply::Refused("refused")));
    assert_eq!(decode_reply(&[7, 200]), Some(Reply::Refused("refused")));
    // Unknown kinds, a bool that is not 0 or 1, invalid UTF-8.
    assert_eq!(decode_msg(&[99]), None);
    assert_eq!(decode_msg(&[2, 1, 0, 0, 0, 0, 0, 0, 0, 2]), None);
    assert_eq!(decode_request(&[2, 1, 0, 0, 0, 0xff]), None);
    assert_eq!(decode_request(&[9]), None);
    assert_eq!(decode_reply(&[0]), None);
    assert_eq!(decode_msg(&[]), None);
}

#[test]
fn counts_larger_than_the_bytes_left_and_oversize_input_are_refused() {
    // An append that claims four billion entries.
    let mut b = vec![5];
    b.extend_from_slice(&[0; 40]);
    b.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(decode_msg(&b), None);
    let mut p = vec![6, 0];
    p.extend_from_slice(&[0; 7]);
    p.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(decode_reply(&p), None);
    // A page of values that claims more registers than its bytes hold.
    let mut v = vec![20, 1];
    v.extend_from_slice(&3_u32.to_le_bytes());
    v.extend_from_slice(&[0; 40]);
    assert_eq!(decode_reply(&v), None);
    let big = vec![0; MAX_WIRE + 1];
    assert_eq!(decode_msg(&big), None);
    assert_eq!(decode_request(&big), None);
    assert_eq!(decode_reply(&big), None);
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng::new(5);
    for _ in 0..20_000 {
        let n = rng.range(0, 80) as usize;
        let b: Vec<u8> = (0..n).map(|_| rng.draw() as u8).collect();
        let _ = decode_msg(&b);
        let _ = decode_request(&b);
        let _ = decode_reply(&b);
    }
}
