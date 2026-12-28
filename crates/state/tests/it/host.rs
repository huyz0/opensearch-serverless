//! A replica driven over a disk, with no simulation in between
//! (docs/specs/ebs-state-role AC-22).
// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::VecDeque;
use std::sync::Arc;

use oss_state::disk::Disk;
use oss_state::fsdisk::FsDisk;
use oss_state::host::{Host, HostError, Out, Settings};
use oss_state::sim::SimDisk;
use oss_state::{Config, Input, Msg, NodeId, Op, Reply};

struct Group {
    hosts: Vec<Option<Host>>,
    disks: Vec<Arc<dyn Disk>>,
    cut: Vec<bool>,
    wire: VecDeque<(NodeId, NodeId, Msg)>,
    replies: Vec<(u64, Reply)>,
    removed: Vec<usize>,
    settings: Settings,
}

impl Group {
    fn new(disks: Vec<Arc<dyn Disk>>, settings: Settings) -> Self {
        let n = disks.len();
        let mut g = Self {
            hosts: Vec::new(),
            disks,
            cut: vec![false; n],
            wire: VecDeque::new(),
            replies: Vec::new(),
            removed: Vec::new(),
            settings,
        };
        for i in 0..n {
            g.start(i);
        }
        g
    }

    fn start(&mut self, i: usize) {
        let voters: Vec<NodeId> = (0..self.disks.len() as NodeId).collect();
        let cfg = Config {
            seed: 7,
            ..Config::default()
        };
        let host = Host::open(
            i as NodeId,
            voters,
            cfg,
            self.settings.clone(),
            self.disks[i].clone(),
        )
        .unwrap();
        if self.hosts.len() <= i {
            self.hosts.push(Some(host));
        } else {
            self.hosts[i] = Some(host);
        }
    }

    fn input(&mut self, i: usize, input: Input) {
        let Some(h) = self.hosts[i].as_mut() else {
            return;
        };
        for o in h.input(input).unwrap() {
            match o {
                Out::Send { to, msg } => self.wire.push_back((i as NodeId, to, msg)),
                Out::Reply { req, reply } => self.replies.push((req, reply)),
                Out::Removed => self.removed.push(i),
                Out::Members(_) | Out::Split { .. } | Out::SplitCancelled { .. } => {}
            }
        }
    }

    fn round(&mut self) {
        for i in 0..self.hosts.len() {
            self.input(i, Input::Tick);
        }
        let mut guard = 0;
        while let Some((from, to, msg)) = self.wire.pop_front() {
            guard += 1;
            assert!(guard < 100_000, "messages never settle");
            if self.cut[from as usize] || self.cut[to as usize] {
                continue;
            }
            self.input(to as usize, Input::Recv { from, msg });
        }
    }

    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            self.round();
        }
    }

    fn leader(&self) -> Option<usize> {
        (0..self.hosts.len()).find(|i| {
            !self.cut[*i]
                && self.hosts[*i]
                    .as_ref()
                    .is_some_and(|h| h.raft().role() == oss_state::Role::Leader)
        })
    }

    fn put(&mut self, req: u64, key: &str) -> Reply {
        let l = self.leader().expect("a leader");
        let op = Op::Create {
            key: key.into(),
            value: vec![req as u8; 20],
            rand: req,
        };
        self.input(l, Input::Propose { req, op });
        self.rounds(3);
        let at = self
            .replies
            .iter()
            .position(|(r, _)| *r == req)
            .expect("answered");
        self.replies.remove(at).1
    }
}

fn sim_disks(n: u64) -> Vec<Arc<dyn Disk>> {
    (0..n).map(|i| SimDisk::new(i) as Arc<dyn Disk>).collect()
}

fn fingerprints(g: &Group) -> Vec<u64> {
    g.hosts
        .iter()
        .flatten()
        .map(|h| h.raft().kv().fingerprint())
        .collect()
}

#[test]
fn a_group_of_hosts_elects_replicates_and_restarts_from_disk() {
    let mut g = Group::new(sim_disks(3), Settings::default());
    g.rounds(60);
    assert!(g.leader().is_some());
    for i in 0..10 {
        assert!(matches!(g.put(i + 1, &format!("k{i}")), Reply::Swap(_)));
    }
    g.rounds(5);
    let f = fingerprints(&g);
    assert!(f.iter().all(|x| *x == f[0]), "{f:?}");
    // A follower restarts from what it wrote.
    let follower = (0..3).find(|i| Some(*i) != g.leader()).unwrap();
    g.hosts[follower] = None;
    g.start(follower);
    g.rounds(20);
    let f = fingerprints(&g);
    assert!(f.iter().all(|x| *x == f[0]), "{f:?}");
    assert_eq!(g.hosts[follower].as_ref().unwrap().raft().kv().len(), 10);
}

#[test]
fn a_replica_behind_the_log_is_sent_a_snapshot_over_a_real_directory() {
    let root = std::env::temp_dir().join(format!("oss-state-host-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let disks: Vec<Arc<dyn Disk>> = (0..3)
        .map(|i| FsDisk::open(root.join(format!("r{i}"))).unwrap() as Arc<dyn Disk>)
        .collect();
    let settings = Settings {
        snapshot_every: 10,
        snapshot_log_bytes: 0,
        snapshot_chunk: 200,
        segment_bytes: 600,
        inline_below: 0,
    };
    let mut g = Group::new(disks, settings);
    g.rounds(60);
    let l = g.leader().unwrap();
    let lagging = (0..3).find(|i| *i != l).unwrap();
    g.cut[lagging] = true;
    for i in 0..60 {
        assert!(matches!(
            g.put(i + 1, &format!("key-{i:03}")),
            Reply::Swap(_)
        ));
    }
    assert!(g.hosts[l].as_ref().unwrap().raft().snapshot_index() > 0);
    g.cut[lagging] = false;
    g.rounds(80);
    let f = fingerprints(&g);
    assert!(f.iter().all(|x| *x == f[0]), "{f:?}");
    let h = g.hosts[lagging].as_ref().unwrap();
    assert_eq!(h.raft().kv().len(), 60);
    assert!(h.raft().snapshot_index() > 0, "it caught up by snapshot");
    // Everything restarts from the directories.
    for host in &mut g.hosts[..3] {
        *host = None;
    }
    for i in 0..3 {
        g.start(i);
    }
    g.rounds(60);
    assert!(matches!(g.put(1_000, "after"), Reply::Swap(_)));
    g.rounds(5);
    let f = fingerprints(&g);
    assert!(f.iter().all(|x| *x == f[0]), "{f:?}");
    assert_eq!(g.hosts[0].as_ref().unwrap().raft().kv().len(), 61);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_disk_finishes_the_host() {
    let disk = SimDisk::new(9);
    let mut h = Host::open(
        0,
        vec![0],
        Config::default(),
        Settings::default(),
        disk.clone(),
    )
    .unwrap();
    disk.set_sync_failure(1000);
    let mut failed = false;
    for _ in 0..200 {
        if h.input(Input::Tick).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed);
    assert!(matches!(h.input(Input::Tick), Err(HostError::Io(_))));
}

#[test]
fn a_directory_keeps_its_replica_and_member_list_and_a_batch_syncs_once() {
    let disk = SimDisk::new(11);
    let mut h = Host::open(
        0,
        vec![0],
        Config::default(),
        Settings::default(),
        disk.clone(),
    )
    .unwrap();
    for _ in 0..60 {
        h.input(Input::Tick).unwrap();
    }
    let before = disk.sync_count();
    let ops: Vec<Input> = (1..=20)
        .map(|i| Input::Propose {
            req: i,
            op: Op::Create {
                key: format!("k{i}"),
                value: vec![1],
                rand: i,
            },
        })
        .collect();
    let out = h.batch(ops).unwrap();
    let replies = out
        .iter()
        .filter(|o| matches!(o, Out::Reply { .. }))
        .count();
    assert_eq!(replies, 20);
    assert!(
        disk.sync_count() - before <= 4,
        "{}",
        disk.sync_count() - before
    );
    drop(h);
    // Another id is refused; another member list is not: the group changes
    // its members, so the directory's own bootstrap list is the one used.
    let r = Host::open(
        1,
        vec![0],
        Config::default(),
        Settings::default(),
        disk.clone(),
    );
    assert!(matches!(r, Err(HostError::Corrupt(_))));
    let other = Host::open(
        0,
        vec![0, 1, 2],
        Config::default(),
        Settings::default(),
        disk.clone(),
    )
    .unwrap();
    assert_eq!(other.raft().members().voters.len(), 1);
    drop(other);
    Host::open(
        0,
        vec![0],
        Config::default(),
        Settings::default(),
        disk.clone(),
    )
    .unwrap();
    // An identity file with no log is a directory that lost its log; a
    // half-written one in a fresh directory is finished.
    let lost = SimDisk::new(13);
    {
        let _ = Host::open(
            0,
            vec![0],
            Config::default(),
            Settings::default(),
            lost.clone(),
        )
        .unwrap();
    }
    for n in lost.names().unwrap() {
        if n.starts_with("wal-") {
            lost.remove(&n).unwrap();
        }
    }
    assert!(matches!(
        Host::open(0, vec![0], Config::default(), Settings::default(), lost),
        Err(HostError::Corrupt(_))
    ));
    let half = SimDisk::new(14);
    half.open("identity", true)
        .unwrap()
        .append(b"oss-state-id")
        .unwrap();
    Host::open(
        0,
        vec![0],
        Config::default(),
        Settings::default(),
        half.clone(),
    )
    .unwrap();
    Host::open(0, vec![0], Config::default(), Settings::default(), half).unwrap();
    // A log with no identity file is not this replica's.
    let stray = SimDisk::new(12);
    stray
        .open("wal-00000000000000000001", true)
        .unwrap()
        .append(b"x")
        .unwrap();
    assert!(matches!(
        Host::open(0, vec![0], Config::default(), Settings::default(), stray),
        Err(HostError::Corrupt(_))
    ));
}

#[test]
fn a_removed_replica_writes_a_retired_mark_and_is_never_opened_again() {
    let mut g = Group::new(sim_disks(3), Settings::default());
    g.rounds(60);
    let leader = g.leader().expect("a leader");
    let victim = (0..3).find(|i| *i != leader).unwrap();
    let op = Op::Member(oss_state::members::MemberOp::Remove {
        id: victim as NodeId,
    });
    g.input(leader, Input::Propose { req: 1, op });
    g.rounds(20);
    assert_eq!(g.removed, vec![victim], "only the removed replica retires");
    assert!(
        g.disks[victim]
            .names()
            .unwrap()
            .iter()
            .any(|n| n == "retired")
    );
    assert!(
        g.disks[leader]
            .names()
            .unwrap()
            .iter()
            .all(|n| n != "retired")
    );
    g.hosts[victim] = None;
    let again = Host::open(
        victim as NodeId,
        vec![0, 1, 2],
        Config::default(),
        Settings::default(),
        g.disks[victim].clone(),
    );
    assert!(
        matches!(&again, Err(HostError::Corrupt(why)) if why.contains("removed from its group")),
        "{:?}",
        again.err()
    );
}
