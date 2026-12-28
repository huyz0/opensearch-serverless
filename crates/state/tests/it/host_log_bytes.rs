//! A host cuts its log by the bytes it holds: once the entries applied
//! since the last snapshot reach the floor or the registers' size, and not
//! while a follower is being sent a snapshot (docs/specs/metadata-on-state
//! AC-47).
// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::VecDeque;
use std::sync::Arc;

use oss_state::disk::Disk;
use oss_state::host::{Host, Out, Settings};
use oss_state::sim::SimDisk;
use oss_state::{Config, Input, Msg, NodeId, Op, Role};

const VALUE: usize = 1_024;
// Messages delivered for each write in the slow transfer: enough that
// pieces keep arriving, too few to finish before four bounds of writes.
const DELIVER: usize = 5;

struct Group {
    hosts: Vec<Host>,
    cut: Vec<bool>,
    wire: VecDeque<(NodeId, NodeId, Msg)>,
}

impl Group {
    fn new(settings: &Settings) -> Self {
        let voters: Vec<NodeId> = vec![0, 1, 2];
        let hosts = (0..3u64)
            .map(|i| {
                let cfg = Config {
                    seed: 7,
                    ..Config::default()
                };
                let disk = SimDisk::new(i) as Arc<dyn Disk>;
                Host::open(i, voters.clone(), cfg, settings.clone(), disk).unwrap()
            })
            .collect();
        let mut g = Self {
            hosts,
            cut: vec![false; 3],
            wire: VecDeque::new(),
        };
        g.rounds(60);
        assert!(g.leader().is_some(), "a leader");
        g
    }

    fn input(&mut self, i: usize, input: Input) {
        for o in self.hosts[i].input(input).unwrap() {
            if let Out::Send { to, msg } = o {
                self.wire.push_back((i as NodeId, to, msg));
            }
        }
    }

    // Delivers at most `n` messages, in order.
    fn deliver(&mut self, n: usize) {
        for _ in 0..n {
            let Some((from, to, msg)) = self.wire.pop_front() else {
                return;
            };
            if self.cut[from as usize] || self.cut[to as usize] {
                continue;
            }
            self.input(to as usize, Input::Recv { from, msg });
        }
    }

    fn tick(&mut self) {
        for i in 0..self.hosts.len() {
            self.input(i, Input::Tick);
        }
    }

    fn rounds(&mut self, n: usize) {
        for _ in 0..n {
            self.tick();
            self.deliver(100_000);
            assert!(self.wire.is_empty(), "messages never settle");
        }
    }

    fn leader(&self) -> Option<usize> {
        (0..self.hosts.len())
            .find(|i| !self.cut[*i] && self.hosts[*i].raft().role() == Role::Leader)
    }

    // Proposes a create of `key` with a 1 KiB value. A create of a key that
    // exists is refused but still logged, so it grows the log and not the
    // registers.
    fn propose(&mut self, req: u64, key: &str) {
        let l = self.leader().expect("a leader");
        let op = Op::Create {
            key: key.into(),
            value: vec![req as u8; VALUE],
            rand: req,
        };
        self.input(l, Input::Propose { req, op });
    }

    fn put(&mut self, req: u64, key: &str) {
        self.propose(req, key);
        self.rounds(3);
    }

    fn snapshot_index(&self, i: usize) -> u64 {
        self.hosts[i].raft().snapshot_index()
    }
}

fn settings(log_bytes: u64) -> Settings {
    Settings {
        snapshot_every: 0,
        snapshot_log_bytes: log_bytes,
        snapshot_chunk: 256,
        ..Settings::default()
    }
}

#[test]
fn the_log_is_cut_once_it_holds_the_floor_in_bytes() {
    let mut g = Group::new(&settings(8 << 10));
    for i in 0..40 {
        g.put(i + 1, "one");
    }
    for h in 0..3 {
        assert!(g.snapshot_index(h) > 0, "replica {h} never snapshotted");
        let held = g.hosts[h].raft().applied_bytes();
        assert!(
            held < (8 << 10) + 2 * VALUE as u64,
            "replica {h} holds {held} B"
        );
    }
}

#[test]
fn a_log_bytes_bound_of_zero_never_snapshots_by_bytes() {
    let mut g = Group::new(&settings(0));
    for i in 0..40 {
        g.put(i + 1, "one");
    }
    for h in 0..3 {
        assert_eq!(g.snapshot_index(h), 0, "replica {h}");
    }
}

#[test]
fn registers_larger_than_the_floor_let_the_log_grow_to_their_size() {
    let mut g = Group::new(&settings(4 << 10));
    for i in 0..32u64 {
        g.put(i + 1, &format!("key-{i:03}"));
    }
    let l = g.leader().unwrap();
    let state = g.hosts[l].raft().kv().bytes();
    assert!(state >= 32 * VALUE, "{state} B of registers");
    // Writes that grow the log and not the registers: the log is cut
    // about once for each 32 of them, not once every 4 the floor holds.
    let mut gaps = Vec::new();
    let mut last = (g.snapshot_index(l), 0);
    for i in 0..200u64 {
        g.put(100 + i, "key-000");
        let now = g.snapshot_index(l);
        if now != last.0 {
            gaps.push(i - last.1);
            last = (now, i);
        }
    }
    let steady = &gaps[1..];
    assert!(!steady.is_empty(), "{gaps:?}");
    assert!(steady.iter().all(|n| (30..=40).contains(n)), "{gaps:?}");
}

#[test]
fn a_follower_sent_a_snapshot_catches_up_while_writes_go_on() {
    let mut g = Group::new(&settings(4 << 10));
    for i in 0..16u64 {
        g.put(i + 1, &format!("key-{i:03}"));
    }
    let l = g.leader().unwrap();
    let lagging = (0..3).find(|i| *i != l).unwrap();
    g.cut[lagging] = true;
    for i in 0..80u64 {
        g.put(100 + i, "key-000");
    }
    let healed_at = g.snapshot_index(l);
    assert!(healed_at > g.hosts[lagging].raft().last_index());
    g.cut[lagging] = false;
    // Writes go on faster than the snapshot's pieces arrive.
    let mut caught = false;
    for i in 0..600u64 {
        g.propose(1_000 + i, "key-000");
        g.deliver(10);
        if i % 3 == 0 {
            g.tick();
        }
        if g.snapshot_index(lagging) >= healed_at {
            caught = true;
            break;
        }
    }
    assert!(caught, "the lagging follower never finished its snapshot");
}

#[test]
fn a_voter_down_mid_transfer_holds_the_log_back_for_two_election_windows_at_most() {
    let mut g = Group::new(&settings(4 << 10));
    for i in 0..16u64 {
        g.put(i + 1, &format!("key-{i:03}"));
    }
    let l = g.leader().unwrap();
    let down = (0..3).find(|i| *i != l).unwrap();
    g.cut[down] = true;
    for i in 0..40u64 {
        g.put(50 + i, "key-000");
    }
    // It comes back long enough to be offered a snapshot, then goes for
    // good mid-transfer.
    g.cut[down] = false;
    for _ in 0..20 {
        g.tick();
        g.deliver(4);
        if g.hosts[l].raft().sending_snapshot() {
            break;
        }
    }
    assert!(g.hosts[l].raft().sending_snapshot(), "a transfer started");
    g.cut[down] = true;
    let bound = g.hosts[l].raft().kv().bytes() as u64;
    // Three election windows with no piece acknowledged: it is given up
    // on, and the log goes back to one bound.
    let election = u64::from(Config::default().election_ticks);
    g.rounds(usize::try_from(3 * election).unwrap());
    assert!(!g.hosts[l].raft().sending_snapshot(), "still waiting");
    for i in 0..200u64 {
        g.put(200 + i, "key-000");
        let held = g.hosts[l].raft().applied_bytes();
        assert!(held < bound + 2 * VALUE as u64, "{held} B after {i} writes");
    }
}

#[test]
fn a_transfer_slower_than_the_writes_holds_the_log_to_four_times_the_bound() {
    let mut g = Group::new(&settings(4 << 10));
    for i in 0..16u64 {
        g.put(i + 1, &format!("key-{i:03}"));
    }
    let l = g.leader().unwrap();
    let lagging = (0..3).find(|i| *i != l).unwrap();
    g.cut[lagging] = true;
    for i in 0..80u64 {
        g.put(100 + i, "key-000");
    }
    g.cut[lagging] = false;
    let bound = g.hosts[l].raft().kv().bytes() as u64;
    let first = g.snapshot_index(l);
    // The follower keeps acknowledging pieces, too slowly to finish, and
    // the leader holds the log for it past the bound each time.
    let mut most_after_a_cut = 0;
    for i in 0..400u64 {
        g.propose(1_000 + i, "key-000");
        g.deliver(DELIVER);
        g.tick();
        let held = g.hosts[l].raft().applied_bytes();
        assert!(
            held < 4 * bound + 2 * VALUE as u64,
            "{held} B after {i} writes"
        );
        if g.snapshot_index(l) > first {
            most_after_a_cut = most_after_a_cut.max(held);
        }
    }
    assert!(
        2 * most_after_a_cut > 7 * bound,
        "{most_after_a_cut} B at most"
    );
}
