//! A host that hands its snapshots off to be written elsewhere goes on
//! applying while the file is written, and cuts its log only once the file
//! is reported written (docs/specs/metadata-on-state AC-49), unless its
//! registers are small enough to write on its own thread (AC-52).
// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::VecDeque;
use std::sync::Arc;

use oss_state::disk::Disk;
use oss_state::host::{Host, Out, Settings, SnapshotJob};
use oss_state::sim::SimDisk;
use oss_state::{Bug, Config, Input, Msg, NodeId, Op, Reply, Role, snapshot};

const VALUE: usize = 1_024;

struct Group {
    hosts: Vec<Option<Host>>,
    disks: Vec<Arc<SimDisk>>,
    cut: Vec<bool>,
    wire: VecDeque<(NodeId, NodeId, Msg)>,
    replies: Vec<(u64, Reply)>,
    // Each host's snapshot handed off and not yet written.
    jobs: Vec<Option<SnapshotJob>>,
    // Hosts whose snapshots are written as soon as they are handed off.
    at_once: Vec<bool>,
    // Registers' bytes below which a host writes its own snapshot.
    inline_below: u64,
    bug: Bug,
}

impl Group {
    fn new(bug: Bug) -> Self {
        Self::inline_below(bug, 0)
    }

    fn inline_below(bug: Bug, inline_below: u64) -> Self {
        let mut g = Self {
            hosts: Vec::new(),
            disks: (0..3).map(SimDisk::new).collect(),
            cut: vec![false; 3],
            wire: VecDeque::new(),
            replies: Vec::new(),
            jobs: vec![None, None, None],
            at_once: vec![true; 3],
            inline_below,
            bug,
        };
        for i in 0..3 {
            g.hosts.push(None);
            g.start(i);
        }
        g.rounds(60);
        assert!(g.leader().is_some(), "a leader");
        g
    }

    fn start(&mut self, i: usize) {
        let cfg = Config {
            seed: 7,
            bug: self.bug,
            ..Config::default()
        };
        let settings = Settings {
            snapshot_every: 0,
            snapshot_log_bytes: 4 << 10,
            snapshot_chunk: 256,
            segment_bytes: 4_096,
            inline_below: self.inline_below,
        };
        let disk = Arc::clone(&self.disks[i]) as Arc<dyn Disk>;
        self.jobs[i] = None;
        // A replica whose directory does not fit together stays down.
        self.hosts[i] = Host::open(i as NodeId, vec![0, 1, 2], cfg, settings, disk)
            .ok()
            .map(|mut host| {
                host.write_snapshots_elsewhere();
                host
            });
    }

    fn host(&self, i: usize) -> &Host {
        self.hosts[i].as_ref().unwrap()
    }

    fn input(&mut self, i: usize, input: Input) {
        let Some(h) = self.hosts[i].as_mut() else {
            return;
        };
        for o in h.input(input).unwrap() {
            match o {
                Out::Send { to, msg } => self.wire.push_back((i as NodeId, to, msg)),
                Out::Reply { req, reply } => self.replies.push((req, reply)),
                _ => {}
            }
        }
        if let Some(job) = h.take_snapshot_job() {
            assert!(self.jobs[i].is_none(), "a second job while one is written");
            self.jobs[i] = Some(job);
            if self.at_once[i] {
                self.write(i);
            }
        }
    }

    // Writes host `i`'s snapshot and reports it.
    fn write(&mut self, i: usize) {
        let job = self.jobs[i].take().expect("a job");
        let index = job.index();
        let written = job.run();
        let h = self.hosts[i].as_mut().unwrap();
        h.snapshot_written(index, written).unwrap();
    }

    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            for i in 0..3 {
                self.input(i, Input::Tick);
            }
            while let Some((from, to, msg)) = self.wire.pop_front() {
                if self.cut[from as usize] || self.cut[to as usize] {
                    continue;
                }
                self.input(to as usize, Input::Recv { from, msg });
            }
        }
    }

    fn leader(&self) -> Option<usize> {
        (0..3).find(|i| {
            !self.cut[*i]
                && self.hosts[*i]
                    .as_ref()
                    .is_some_and(|h| h.raft().role() == Role::Leader)
        })
    }

    fn put(&mut self, req: u64, key: &str) -> Reply {
        let l = self.leader().expect("a leader");
        let op = Op::Create {
            key: key.into(),
            value: vec![req as u8; VALUE],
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

    // Writes until host `i` hands a snapshot off: a few registers, then
    // creates of one that exists, refused but logged, so the log outgrows
    // the registers.
    fn until_handed_off(&mut self, i: usize, from: u64) -> u64 {
        for n in 0..200 {
            self.put(from + n, &format!("key-{:04}", (from + n).min(4)));
            if self.jobs[i].is_some() {
                return from + n + 1;
            }
        }
        panic!("host {i} never handed a snapshot off");
    }
}

fn has(disk: &SimDisk, index: u64) -> bool {
    disk.names().unwrap().contains(&snapshot::name(index))
}

#[test]
fn the_log_is_cut_only_once_the_snapshot_handed_off_is_written() {
    let mut g = Group::new(Bug::None);
    let l = g.leader().unwrap();
    g.at_once[l] = false;
    let next = g.until_handed_off(l, 1);
    let index = g.jobs[l].as_ref().unwrap().index();
    let state = g.host(l).raft().kv().fingerprint();
    let covered = g.host(l).raft().snapshot_index();
    assert!(covered < index);
    // Writes go on while the file is written, and the log stays whole.
    for n in 0..20 {
        assert!(matches!(
            g.put(next + n, &format!("key-{:04}", next + n)),
            Reply::Swap(_)
        ));
    }
    assert_eq!(g.host(l).raft().snapshot_index(), covered);
    assert!(g.jobs[l].as_ref().is_some_and(|j| j.index() == index));
    g.write(l);
    assert_eq!(g.host(l).raft().snapshot_index(), index);
    assert!(has(&g.disks[l], index));
    // The file holds the registers as they were at its index.
    let loaded = snapshot::load_newest(g.disks[l].as_ref(), 1 << 30)
        .unwrap()
        .unwrap();
    assert_eq!(loaded.meta.index, index);
    assert_eq!(loaded.kv.fingerprint(), state);
    // The writes made meanwhile still count toward the next one.
    assert!(g.host(l).raft().applied_bytes() >= 20 * VALUE as u64);
}

// A crash while the snapshot is being written loses nothing: the log was
// not cut, so a restart finds every entry it had applied. Returns the last
// index the restarted replica holds (snapshot or log) against the index it
// had applied.
fn crash_while_writing(bug: Bug) -> (u64, u64) {
    let mut g = Group::new(bug);
    let l = g.leader().unwrap();
    let f = (0..3).find(|i| *i != l).unwrap();
    g.at_once[f] = false;
    let _ = g.until_handed_off(f, 1);
    let applied = g.host(f).raft().applied_index();
    // The follower crashes with its snapshot unwritten.
    g.hosts[f] = None;
    g.jobs[f] = None;
    g.disks[f].crash(0);
    g.start(f);
    let held = g.hosts[f].as_ref().map_or(0, |h| h.raft().last_index());
    (held, applied)
}

#[test]
fn a_crash_before_the_snapshot_is_written_loses_no_entry() {
    let (held, applied) = crash_while_writing(Bug::None);
    assert!(held >= applied, "{held} of {applied}");
}

#[test]
fn the_planted_cut_before_the_write_loses_entries_in_a_crash() {
    let (held, applied) = crash_while_writing(Bug::CutBeforeSnapshotWritten);
    assert!(held < applied, "{held} of {applied}");
}

// A follower hands a snapshot off, then, cut off, falls behind the
// leader's next snapshots and is sent one, all before its own write
// finishes. Returns the group, the follower, its own index and the one
// installed.
fn installed_while_writing() -> (Group, usize, u64, u64) {
    let mut g = Group::new(Bug::None);
    let l = g.leader().unwrap();
    let f = (0..3).find(|i| *i != l).unwrap();
    g.at_once[f] = false;
    let mut next = g.until_handed_off(f, 1);
    let own = g.jobs[f].as_ref().unwrap().index();
    g.cut[f] = true;
    let start = g.host(l).raft().snapshot_index();
    while g.host(l).raft().snapshot_index() <= start {
        assert!(next < 1_000, "the leader never snapshotted");
        g.put(next, "key-0001");
        next += 1;
    }
    let leaders = g.host(l).raft().snapshot_index();
    g.cut[f] = false;
    g.rounds(40);
    let installed = g.host(f).raft().snapshot_index();
    assert!(installed >= leaders && installed > own, "{installed}");
    (g, f, own, installed)
}

#[test]
fn a_snapshot_installed_while_one_is_written_wins_and_the_older_file_goes() {
    let (mut g, f, own, installed) = installed_while_writing();
    let l = g.leader().unwrap();
    // Its own write finishes late: the file is written and then deleted.
    g.write(f);
    assert_eq!(g.host(f).raft().snapshot_index(), installed);
    assert!(!has(&g.disks[f], own), "the older file stays");
    assert!(has(&g.disks[f], installed));
    assert_eq!(
        g.host(f).raft().kv().fingerprint(),
        g.host(l).raft().kv().fingerprint()
    );
}

#[test]
fn a_late_write_that_failed_after_an_install_fails_nothing() {
    let (mut g, f, own, installed) = installed_while_writing();
    // The install's prune took the file mid-write.
    let _ = g.jobs[f].take();
    let gone = std::io::Error::from(std::io::ErrorKind::NotFound);
    let h = g.hosts[f].as_mut().unwrap();
    h.snapshot_written(own, Err(gone))
        .expect("a superseded write is moot");
    assert_eq!(h.snapshot_in_flight(), None);
    assert_eq!(h.raft().snapshot_index(), installed);
    g.rounds(5);
}

#[test]
fn an_export_waits_for_the_snapshot_being_written() {
    let mut g = Group::new(Bug::None);
    let l = g.leader().unwrap();
    g.at_once[l] = false;
    let _ = g.until_handed_off(l, 1);
    let h = g.hosts[l].as_mut().unwrap();
    assert!(h.export().is_err());
    assert!(h.snapshot_in_flight().is_some());
    g.write(l);
    let h = g.hosts[l].as_mut().unwrap();
    let export = h.export().expect("exports once written");
    assert_eq!(export.meta.index, h.raft().applied_index());
}

#[test]
fn a_host_writes_a_snapshot_of_small_registers_itself_and_hands_off_a_large_one() {
    let mut g = Group::inline_below(Bug::None, 3 * VALUE as u64);
    let l = g.leader().unwrap();
    g.at_once[l] = false;
    // Two registers (2 KiB) are under the bound: the leader snapshots and
    // cuts its log with nothing handed off.
    let mut next = 1;
    while g.host(l).raft().snapshot_index() == 0 {
        assert!(next < 200, "never snapshotted");
        g.put(next, &format!("key-{:04}", next.min(2)));
        next += 1;
    }
    assert!(g.jobs[l].is_none(), "a small snapshot was handed off");
    assert!(has(&g.disks[l], g.host(l).raft().snapshot_index()));
    // Three more registers put them over it: the next is handed off.
    for n in 0..3 {
        g.put(next + n, &format!("big-{n}"));
    }
    let _ = g.until_handed_off(l, next + 3);
    assert!(g.host(l).raft().kv().bytes() >= 3 * VALUE);
}
