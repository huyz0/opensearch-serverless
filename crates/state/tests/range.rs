//! Key ranges and the split of one (docs/specs/ebs-state-role AC-29,
//! ADR 0906): bounds and a pending split are replicated state, a frozen
//! half answers `Moving`, each replica cuts the same child, and a child
//! made from the cuts serves what the parent gave up.

use oss_state::range::RangeOp;
use oss_state::sim::{Chaos, Req, Sim, SimConfig};
use oss_state::wire::{Request, decode_reply, decode_request, encode_reply, encode_request};
use oss_state::{Kv, Op, Reply};

fn op(kv: &mut Kv, index: u64, op: Op) -> Reply {
    kv.apply_at(&op, index)
}

fn create(key: &str) -> Op {
    Op::Create {
        key: key.to_owned(),
        value: b"v".to_vec(),
        rand: 7,
    }
}

fn init(kv: &mut Kv, start: &str, end: Option<&str>) {
    let reply = op(
        kv,
        1,
        Op::Range(RangeOp::Init {
            start: start.to_owned(),
            end: end.map(str::to_owned),
        }),
    );
    assert_eq!(reply, Reply::Done);
}

fn split(at: &str, child: u64) -> Op {
    Op::Range(RangeOp::Split {
        at: at.to_owned(),
        child,
        replicas: vec![0, 1, 2],
    })
}

#[test]
fn a_range_refuses_keys_outside_it_and_a_frozen_half_answers_moving() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "b", Some("x"));
    assert!(matches!(
        op(&mut kv, 2, create("a")),
        Reply::WrongRange { epoch: 1, .. }
    ));
    assert!(matches!(
        op(&mut kv, 3, create("x")),
        Reply::WrongRange { .. }
    ));
    for k in ["c", "m", "q"] {
        assert!(matches!(op(&mut kv, 4, create(k)), Reply::Swap(_)), "{k}");
    }
    assert_eq!(op(&mut kv, 5, split("m", 9)), Reply::Done);
    // The lower half is served; the upper is frozen for writes and reads.
    assert!(matches!(op(&mut kv, 6, create("d")), Reply::Swap(_)));
    assert!(matches!(
        op(&mut kv, 7, create("n")),
        Reply::Moving { child: 9, .. }
    ));
    assert!(matches!(
        kv.query(&oss_state::Query::Get { key: "m".into() }),
        Reply::Moving { child: 9, .. }
    ));
    // A listing shows only what the group serves.
    let Reply::Page { keys, .. } = kv.query(&oss_state::Query::List {
        prefix: String::new(),
        start_after: None,
        max: 100,
    }) else {
        panic!("a page");
    };
    let names: Vec<&str> = keys.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["c", "d"]);
}

#[test]
fn a_split_cuts_the_frozen_keys_and_shrink_drops_them() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "", None);
    for k in ["a", "m", "n", "z"] {
        assert!(matches!(op(&mut kv, 2, create(k)), Reply::Swap(_)));
    }
    assert_eq!(op(&mut kv, 3, split("m", 9)), Reply::Done);
    // A second split, a used child id and a split key outside are refused.
    assert!(matches!(op(&mut kv, 4, split("n", 10)), Reply::Refused(_)));
    let child = kv.cut_child().expect("a cut");
    let held: Vec<&str> = child.iter().map(|(k, _, _)| k).collect();
    assert_eq!(held, ["m", "n", "z"]);
    assert_eq!(child.range().start, "m");
    assert_eq!(child.range().epoch, 1);
    // Shrink of another child does nothing; of this one ends the range.
    assert_eq!(
        op(&mut kv, 5, Op::Range(RangeOp::Shrink { child: 4 })),
        Reply::Done
    );
    assert!(kv.range().pending.is_some());
    assert_eq!(
        op(&mut kv, 6, Op::Range(RangeOp::Shrink { child: 9 })),
        Reply::Done
    );
    let held: Vec<&str> = kv.iter().map(|(k, _, _)| k).collect();
    assert_eq!(held, ["a"]);
    assert_eq!(kv.range().end.as_deref(), Some("m"));
    assert!(matches!(
        op(&mut kv, 7, create("n")),
        Reply::WrongRange { .. }
    ));
    // The bytes charged fell to what the one key held.
    let mut only_a = Kv::new(1 << 20);
    assert!(matches!(op(&mut only_a, 2, create("a")), Reply::Swap(_)));
    assert_eq!(kv.bytes(), only_a.bytes());
    assert_eq!(child.bytes(), {
        let mut c = Kv::new(1 << 20);
        for k in ["m", "n", "z"] {
            assert!(matches!(op(&mut c, 2, create(k)), Reply::Swap(_)));
        }
        c.bytes()
    });
    // The id is not used again.
    assert!(matches!(op(&mut kv, 8, split("a", 9)), Reply::Refused(_)));
}

#[test]
fn a_cancelled_split_lifts_the_freeze_and_a_tampered_cut_is_not_made() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "", None);
    assert!(matches!(op(&mut kv, 2, create("q")), Reply::Swap(_)));
    assert_eq!(op(&mut kv, 3, split("m", 9)), Reply::Done);
    // Keys cannot change under the freeze, so the cut matches its digest;
    // a replica whose frozen keys differ from what the entry fixed makes no
    // child.
    let mut other = kv.clone();
    assert!(other.load("r", 5, b"extra"));
    assert!(other.cut_child().is_none());
    assert!(kv.cut_child().is_some());
    assert!(matches!(
        op(&mut kv, 4, Op::Range(RangeOp::CancelSplit { child: 1 })),
        Reply::Refused(_)
    ));
    assert_eq!(
        op(&mut kv, 5, Op::Range(RangeOp::CancelSplit { child: 9 })),
        Reply::Done
    );
    assert!(matches!(op(&mut kv, 6, create("r")), Reply::Swap(_)));
}

#[test]
fn bounds_and_a_pending_split_survive_the_wire_and_the_encoding() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "b", Some("x"));
    assert_eq!(op(&mut kv, 2, split("m", 9)), Reply::Done);
    let state = kv.range().clone();
    assert_eq!(
        oss_state::range::RangeState::decode(&state.encode()),
        Some(state)
    );
    let ops = [
        Op::Range(RangeOp::Init {
            start: "a".into(),
            end: None,
        }),
        split("m", 3),
        Op::Range(RangeOp::Shrink { child: 3 }),
        Op::Range(RangeOp::CancelSplit { child: 3 }),
    ];
    for o in ops {
        let mut bytes = Vec::new();
        encode_request(&Request::Op(o.clone()), &mut bytes);
        assert_eq!(decode_request(&bytes), Some(Request::Op(o)));
    }
    for r in [
        Reply::WrongRange {
            start: "a".into(),
            end: Some("z".into()),
            epoch: 4,
        },
        Reply::WrongRange {
            start: String::new(),
            end: None,
            epoch: 0,
        },
        Reply::Moving {
            at: "m".into(),
            child: 9,
        },
    ] {
        let mut bytes = Vec::new();
        encode_reply(&r, &mut bytes);
        assert_eq!(decode_reply(&bytes), Some(r));
    }
}

fn rough(seed: u64) -> SimConfig {
    let mut cfg = SimConfig::new(seed);
    cfg.drop = 40;
    cfg.dup = 20;
    cfg.delay = (1, 6);
    cfg.segment_bytes = 2_048;
    cfg.snapshot_every = 14;
    cfg.snapshot_chunk = 300;
    cfg
}

fn kv_of(sim: &Sim, id: u64) -> Option<Kv> {
    sim.raft(id).map(|r| r.kv().clone())
}

#[test]
fn a_range_splits_under_faults_and_the_child_made_from_the_cuts_serves_the_upper_half() {
    for seed in 0..12 {
        let mut parent = Sim::new(rough(seed));
        parent.add_clients(4);
        for _ in 0..80 {
            parent.advance();
        }
        let leader = parent.leader().expect("a leader");
        let reply = parent.ask(
            leader,
            Req::Op(Op::Range(RangeOp::Init {
                start: String::new(),
                end: None,
            })),
            200,
        );
        assert_eq!(reply, Some(Reply::Done), "seed {seed}");
        let chaos = Chaos {
            crash: 5,
            down: (5, 40),
            partition: 12,
            member: 0,
        };
        parent.run(1_500, 5, &chaos);
        // The clients write k0..k4; the split is at k2.
        let mut done = false;
        for _ in 0..30 {
            let Some(l) = parent.leader() else {
                parent.run(100, 5, &chaos);
                continue;
            };
            let r = parent.ask(
                l,
                Req::Op(Op::Range(RangeOp::Split {
                    at: "k2".into(),
                    child: 77,
                    replicas: vec![0, 1, 2],
                })),
                300,
            );
            if r == Some(Reply::Done) || r == Some(Reply::Refused("a split is already pending")) {
                done = true;
                break;
            }
            parent.run(100, 5, &chaos);
        }
        assert!(done, "seed {seed}: no split");
        parent.run(800, 5, &chaos);
        parent.settle(3_000);
        parent
            .verdict()
            .unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        assert!(
            parent.violations().is_empty(),
            "seed {seed}: {:?}",
            parent.violations()
        );
        // Every replica that applied the split cuts the same child.
        let mut cuts = Vec::new();
        for id in 0..3 {
            let Some(kv) = kv_of(&parent, id) else {
                continue;
            };
            if kv.range().pending.is_some() {
                cuts.push((id, kv.cut_child().expect("a cut")));
            }
        }
        assert!(cuts.len() >= 2, "seed {seed}: {} replicas cut", cuts.len());
        let first = cuts[0].1.fingerprint();
        assert!(
            cuts.iter().all(|(_, c)| c.fingerprint() == first),
            "seed {seed}"
        );
        assert!(cuts[0].1.iter().all(|(k, _, _)| k >= "k2"), "seed {seed}");
        // The child group: its replicas start from their cuts.
        let mut cfg = rough(seed ^ 0x55);
        cfg.nodes = 3;
        cfg.seeds = (0..3)
            .map(|id| {
                cuts.iter()
                    .find(|(i, _)| *i == id)
                    .map_or_else(|| cuts[0].1.clone(), |(_, c)| c.clone())
            })
            .collect();
        let mut child = Sim::new(cfg);
        // No clients: the checker starts from empty registers, and the
        // child starts with the cut.
        child.run(
            600,
            5,
            &Chaos {
                crash: 5,
                down: (5, 40),
                partition: 12,
                member: 0,
            },
        );
        child.settle(3_000);
        assert!(
            child.violations().is_empty(),
            "seed {seed} child: {:?}",
            child.violations()
        );
        // With no client waiting, settle returns at once: let it elect.
        for _ in 0..800 {
            child.advance();
        }
        let lead = child.leader().expect("the child elects");
        let ckv = kv_of(&child, lead).unwrap();
        assert!(ckv.iter().all(|(k, _, _)| k >= "k2"), "seed {seed}");
        // The child serves its half: a held key swaps with the generation
        // the parent gave it, a new key is created, a key below it is out.
        let (k, g, _) = cuts[0]
            .1
            .iter()
            .next()
            .map(|(k, g, v)| (k.to_owned(), g, v.len()))
            .expect("a key");
        let swap = Op::Swap {
            key: k.clone(),
            expected: g,
            value: b"w".to_vec(),
            rand: 3,
        };
        let r = child.ask(lead, Req::Op(swap), 400);
        assert!(
            matches!(
                r,
                Some(Reply::Swap(oss_blob::register::SwapOutcome::Applied(_)))
            ),
            "seed {seed}: {r:?}"
        );
        let r = child.ask(lead, Req::Op(create("k0")), 400);
        assert!(
            matches!(r, Some(Reply::WrongRange { .. })),
            "seed {seed}: {r:?}"
        );
        // Every key the cut held is still in the child (nothing lost).
        for (k, _, _) in cuts[0].1.iter() {
            assert!(ckv.iter().any(|(c, _, _)| c == k), "seed {seed}: {k} lost");
        }
        // The parent shrinks: none of the upper half is left in it.
        for _ in 0..30 {
            let Some(l) = parent.leader() else {
                parent.run(100, 5, &chaos);
                continue;
            };
            if parent.ask(l, Req::Op(Op::Range(RangeOp::Shrink { child: 77 })), 300)
                == Some(Reply::Done)
            {
                break;
            }
            parent.run(100, 5, &chaos);
        }
        parent.settle(3_000);
        for _ in 0..800 {
            parent.advance();
        }
        let l = parent.leader().expect("a parent leader");
        let pkv = kv_of(&parent, l).unwrap();
        assert!(pkv.iter().all(|(k, _, _)| k < "k2"), "seed {seed}");
        assert_eq!(pkv.range().end.as_deref(), Some("k2"));
    }
}
