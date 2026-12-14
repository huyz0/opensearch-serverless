//! A host announces the split it applied and a seeded directory starts
//! the child from the cut (docs/specs/ebs-state-role AC-31).
// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use oss_state::command::{Query, Reply};
use oss_state::host::{Host, Out, Settings};
use oss_state::range::RangeOp;
use oss_state::sim::SimDisk;
use oss_state::{Config, Input, Op};

fn open(disk: std::sync::Arc<SimDisk>) -> Host {
    Host::open(0, vec![0], Config::default(), Settings::default(), disk).unwrap()
}

fn elect(h: &mut Host) {
    for _ in 0..60 {
        h.input(Input::Tick).unwrap();
    }
}

fn propose(h: &mut Host, req: u64, op: Op) -> (Reply, Vec<Out>) {
    let mut outs = h.input(Input::Propose { req, op }).unwrap();
    let at = outs
        .iter()
        .position(|o| matches!(o, Out::Reply { req: r, .. } if *r == req))
        .expect("a reply");
    let Out::Reply { reply, .. } = outs.remove(at) else {
        unreachable!()
    };
    (reply, outs)
}

#[test]
fn a_split_is_announced_once_and_a_seeded_directory_serves_the_cut() {
    let mut h = open(SimDisk::new(1));
    elect(&mut h);
    let init = Op::Range(RangeOp::Init {
        start: String::new(),
        end: None,
    });
    assert_eq!(propose(&mut h, 1, init).0, Reply::Done);
    for (i, k) in ["a", "b", "m", "n"].iter().enumerate() {
        let op = Op::Create {
            key: (*k).to_owned(),
            value: k.as_bytes().to_vec(),
            rand: i as u64 + 10,
        };
        assert!(matches!(
            propose(&mut h, 2 + i as u64, op).0,
            Reply::Swap(_)
        ));
    }
    let split = Op::Range(RangeOp::Split {
        at: "m".to_owned(),
        child: 77,
        replicas: vec![0],
    });
    let (reply, outs) = propose(&mut h, 9, split);
    assert_eq!(reply, Reply::Done);
    let cut = outs.into_iter().find_map(|o| match o {
        Out::Split {
            child,
            replicas,
            kv,
        } => Some((child, replicas, kv)),
        _ => None,
    });
    let (child, replicas, kv) = cut.expect("the split is announced");
    assert_eq!((child, replicas.clone()), (77, vec![0]));
    assert_eq!(kv.len(), 2);
    // Announced once: a later input says nothing more of it.
    let again = h.input(Input::Tick).unwrap();
    assert!(!again.iter().any(|o| matches!(o, Out::Split { .. })));

    // The child starts from its cut on a fresh disk.
    let disk = SimDisk::new(2);
    Host::seed(disk.as_ref(), 0, &replicas, &kv).unwrap();
    let mut c = open(disk);
    elect(&mut c);
    let outs = c
        .input(Input::Read {
            req: 1,
            query: Query::Get { key: "n".into() },
        })
        .unwrap();
    let got = outs.iter().find_map(|o| match o {
        Out::Reply { reply, .. } => Some(reply.clone()),
        _ => None,
    });
    assert!(matches!(got, Some(Reply::Value(Some((_, v)))) if v == b"n"));
}

fn split_host() -> (Host, Vec<Out>) {
    let mut h = open(SimDisk::new(3));
    elect(&mut h);
    let init = Op::Range(RangeOp::Init {
        start: String::new(),
        end: None,
    });
    assert_eq!(propose(&mut h, 1, init).0, Reply::Done);
    let create = Op::Create {
        key: "n".into(),
        value: b"n".to_vec(),
        rand: 5,
    };
    assert!(matches!(propose(&mut h, 2, create).0, Reply::Swap(_)));
    let split = Op::Range(RangeOp::Split {
        at: "m".to_owned(),
        child: 77,
        replicas: vec![0],
    });
    let (reply, outs) = propose(&mut h, 3, split);
    assert_eq!(reply, Reply::Done);
    (h, outs)
}

#[test]
fn a_split_taken_back_is_announced_as_cancelled_once() {
    let (mut h, outs) = split_host();
    assert!(outs.iter().any(|o| matches!(o, Out::Split { .. })));
    let (reply, outs) = propose(&mut h, 4, Op::Range(RangeOp::CancelSplit { child: 77 }));
    assert_eq!(reply, Reply::Done);
    let cancelled = |o: &&Out| matches!(o, Out::SplitCancelled { child: 77 });
    assert_eq!(outs.iter().filter(cancelled).count(), 1);
    let later = h.input(Input::Tick).unwrap();
    assert_eq!(later.iter().filter(cancelled).count(), 0);
}

#[test]
fn a_split_that_finished_is_not_announced_as_cancelled() {
    let (mut h, _) = split_host();
    let (reply, outs) = propose(&mut h, 4, Op::Range(RangeOp::Shrink { child: 77 }));
    assert_eq!(reply, Reply::Done);
    assert!(!outs.iter().any(|o| matches!(o, Out::SplitCancelled { .. })));
}

#[test]
fn a_seed_with_no_readable_configuration_is_refused_not_started_empty() {
    use oss_state::disk::Disk;
    use oss_state::host::{Host, HostError};
    let disk = oss_state::sim::SimDisk::new(1);
    let kv = oss_state::Kv::new(1 << 20);
    let eight: Vec<u64> = (0..8).collect();
    assert!(matches!(
        Host::seed(disk.as_ref(), 0, &eight, &kv),
        Err(HostError::Corrupt(_))
    ));
    assert!(matches!(
        Host::seed(disk.as_ref(), 0, &[], &kv),
        Err(HostError::Corrupt(_))
    ));
    assert!(disk.names().unwrap().is_empty(), "nothing was written");
    Host::seed(disk.as_ref(), 0, &[0, 1, 2], &kv).unwrap();
}
