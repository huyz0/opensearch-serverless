//! docs/specs/metadata-on-state AC-36: three voters, each its own process,
//! with the leases on the state group. A quorum lost for less than a lease
//! lifetime or for more comes back with every acknowledged write and no
//! node revoked; a voter killed while the others renew (the group's leader
//! among them, as each is killed in turn) leaves the others writing; a
//! lease planted in the bucket changes nothing.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_format::{NodeLease, lease_key};
use oss_testkit::TempDir;

/// The shortest lifetime the group allows: an election (1 s) and a client
/// deadline (5 s) must stay under half a renewal period, a third of it.
const TTL_MS: u64 = 36_000;

/// A voter that is a process of its own; killed when dropped.
struct Voter {
    child: Child,
    http: SocketAddr,
}

impl Voter {
    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .status()
            .expect("kill runs");
        assert!(status.success(), "kill -{name} failed");
    }

    fn call(&self, method: &str, target: &str, body: Option<&str>) -> support::Reply {
        support::request(self.http, method, target, body.map(str::as_bytes))
    }
}

impl Drop for Voter {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .arg("-CONT")
            .arg(self.child.id().to_string())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Three voters' fixed ports and their shared store and state directories.
struct Fleet {
    _dir: TempDir,
    root: PathBuf,
    transport: [u16; 3],
}

impl Fleet {
    fn new(tag: &str) -> Self {
        let dir = TempDir::new(tag);
        let root = dir.path().to_owned();
        Self {
            _dir: dir,
            root,
            transport: [(); 3].map(|()| oss_testkit::ports::spare_port()),
        }
    }

    fn store(&self) -> PathBuf {
        self.root.join("store")
    }

    /// Starts voter `i` (0..3) and waits until it answers.
    fn start(&self, i: usize) -> Voter {
        let id = format!("n{}", i + 1);
        let voters: Vec<String> = self
            .transport
            .iter()
            .enumerate()
            .map(|(k, p)| format!("{}=n{}@127.0.0.1:{p}", k + 1, k + 1))
            .collect();
        let http: SocketAddr = format!("127.0.0.1:{}", oss_testkit::ports::spare_port())
            .parse()
            .unwrap();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join(format!("{id}.log")))
            .unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_oss-node"))
            .env("OSS_NODE_ID", &id)
            .env("OSS_STORE", "fs")
            .env("OSS_FS_ROOT", self.store())
            .env("OSS_HTTP_ADDR", http.to_string())
            .env(
                "OSS_TRANSPORT_ADDR",
                format!("127.0.0.1:{}", self.transport[i]),
            )
            .env("OSS_LEASE_TTL_MS", TTL_MS.to_string())
            .env("OSS_MEMORY_BYTES", "2147483648")
            .arg(format!(
                "-Eserverless.state.dir={}",
                self.root.join(format!("state-{id}")).display()
            ))
            .arg("-Eserverless.state.enabled=true")
            .arg(format!("-Eserverless.state.voters={}", voters.join(",")))
            .arg("-Eserverless.state.backend=group")
            .arg("-Eserverless.state.metadata.backend=group")
            .arg("-Eserverless.state.membership.backend=group")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("the node binary starts");
        let mut voter = Voter { child, http };
        wait_for(&format!("{id} answers"), 90, || {
            if let Ok(Some(status)) = voter.child.try_wait() {
                panic!(
                    "{id} exited at start ({status}):\n{}",
                    self.log_tail(&id, 20)
                );
            }
            std::net::TcpStream::connect(http).is_ok()
                && support::try_request(http, "GET", "/_cluster/health", None)
                    .is_some_and(|r| r.status == 200)
        });
        voter
    }

    /// The three voters, started together: each waits for a quorum.
    fn three(&self) -> Vec<Voter> {
        std::thread::scope(|s| {
            let started: Vec<_> = (0..3).map(|i| s.spawn(move || self.start(i))).collect();
            started.into_iter().map(|t| t.join().unwrap()).collect()
        })
    }

    /// The last `lines` lines voter `id` logged.
    fn log_tail(&self, id: &str, lines: usize) -> String {
        let Ok(file) = std::fs::File::open(self.root.join(format!("{id}.log"))) else {
            return String::new();
        };
        let mut kept = std::collections::VecDeque::with_capacity(lines);
        for line in std::io::BufRead::lines(std::io::BufReader::new(file)).map_while(Result::ok) {
            if kept.len() == lines {
                kept.pop_front();
            }
            kept.push_back(line);
        }
        Vec::from(kept).join("\n")
    }

    /// The voters that logged a fence: their lease found revoked, or
    /// replaced after it lapsed.
    fn fenced(&self) -> Vec<String> {
        (1..=3)
            .map(|i| format!("n{i}"))
            .filter(|id| {
                std::fs::File::open(self.root.join(format!("{id}.log"))).is_ok_and(|f| {
                    std::io::BufRead::lines(std::io::BufReader::new(f))
                        .map_while(Result::ok)
                        .any(|line| line.contains("lease revoked or lapsed"))
                })
            })
            .collect()
    }

    /// The log epochs node `id` wrote under in the bucket.
    fn epochs(&self, id: &str) -> Vec<u64> {
        let mut found: Vec<u64> = std::fs::read_dir(self.store().join("nodelog").join(id))
            .map(|entries| {
                entries
                    .filter_map(|e| {
                        e.ok()?
                            .file_name()
                            .to_str()?
                            .strip_prefix("e=")?
                            .parse()
                            .ok()
                    })
                    .collect()
            })
            .unwrap_or_default();
        found.sort_unstable();
        found
    }
}

/// The epochs in `found` that the node's running process began: not those
/// left by an earlier process of the same node (`inherited`). A restarted
/// node that takes a shard over writes under the epoch after its last one.
fn own(found: Vec<u64>, inherited: &[u64]) -> Vec<u64> {
    found
        .into_iter()
        .filter(|e| !inherited.contains(e))
        .collect()
}

/// Whether each node kept the epoch it wrote under: one that wrote before
/// writes under the same epochs; one that had not may have begun one. A
/// node revoked and enrolled again begins a newer epoch beside its old.
fn kept_epochs(before: &[Vec<u64>], after: &[Vec<u64>]) -> bool {
    before
        .iter()
        .zip(after)
        .all(|(b, a)| if b.is_empty() { a.len() <= 1 } else { a == b })
}

fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Writes doc `id` through `voter`, retrying until acknowledged within
/// `secs`.
fn write(voter: &Voter, id: &str, secs: u64) {
    let target = format!("/logs/_doc/{id}?refresh=true");
    wait_for(&format!("doc {id} acknowledged"), secs, || {
        voter.call("PUT", &target, Some(r#"{"n":1}"#)).status == 201
    });
}

fn found(voter: &Voter, id: &str) -> bool {
    let r = voter.call("GET", &format!("/logs/_doc/{id}"), None);
    r.status == 200 && r.text().contains(r#""found":true"#)
}

/// Starts three voters, makes the index and writes a doc through each.
fn running(fleet: &Fleet) -> Vec<Voter> {
    let voters = fleet.three();
    wait_for("the index", 60, || {
        matches!(voters[0].call("PUT", "/logs", Some("{}")).status, 200 | 400)
    });
    for (i, v) in voters.iter().enumerate() {
        write(v, &format!("before-{i}"), 60);
    }
    voters
}

/// Stops voters 1 and 2 (SIGSTOP: no release, no renewal) for `outage`,
/// then resumes them; afterwards every voter writes again within a minute,
/// reads every doc written before, and no node wrote under a new epoch (no
/// node was revoked and enrolled again).
fn quorum_lost_for(tag: &str, outage: Duration) {
    let fleet = Fleet::new(tag);
    let voters = running(&fleet);
    let before: Vec<Vec<u64>> = (1..=3).map(|i| fleet.epochs(&format!("n{i}"))).collect();
    voters[1].signal("STOP");
    voters[2].signal("STOP");
    std::thread::sleep(outage);
    voters[1].signal("CONT");
    voters[2].signal("CONT");
    let back = Instant::now();
    for (i, v) in voters.iter().enumerate() {
        write(v, &format!("after-{i}"), 60);
    }
    eprintln!(
        "quorum back for writes on every voter in {:?}",
        back.elapsed()
    );
    for v in &voters {
        for i in 0..3 {
            assert!(found(v, &format!("before-{i}")), "before-{i} lost");
            assert!(found(v, &format!("after-{i}")), "after-{i} lost");
        }
    }
    let after: Vec<Vec<u64>> = (1..=3).map(|i| fleet.epochs(&format!("n{i}"))).collect();
    assert!(
        kept_epochs(&before, &after),
        "a node was revoked and enrolled again: {before:?} then {after:?}"
    );
    assert_eq!(fleet.fenced(), Vec::<String>::new(), "a node was fenced");
}

#[test]
fn a_quorum_lost_for_less_than_a_lease_lifetime_comes_back_with_no_one_revoked() {
    quorum_lost_for("outage-short", Duration::from_millis(TTL_MS / 3));
}

#[test]
fn a_quorum_lost_for_longer_than_a_lease_lifetime_comes_back_with_no_one_revoked() {
    quorum_lost_for("outage-long", Duration::from_millis(TTL_MS + 5_000));
}

#[test]
fn voters_killed_in_turn_leave_the_others_writing_and_lose_no_acknowledged_write() {
    let fleet = Fleet::new("outage-kill");
    let mut voters: Vec<Option<Voter>> = running(&fleet).into_iter().map(Some).collect();
    // A lease in the bucket for a node no one runs, and one saying n2 is
    // revoked: the group's leases are the only ones read.
    let store = FsStore::new(fleet.store()).unwrap();
    for (id, revoked) in [("n9", false), ("n2", true)] {
        let mut planted = NodeLease::new(id, "planted", "127.0.0.1:1", 0);
        planted.expires_at_millis = i64::MAX / 2;
        planted.revoked = revoked;
        let mut buf = vec![0u8; 4096];
        let len = planted.write(&mut buf).unwrap();
        store
            .create_register(&lease_key("", id).unwrap(), &buf[..len])
            .unwrap();
    }
    let mut written = Vec::new();
    // Per voter, the epochs its earlier processes left: none for the first.
    let mut inherited: Vec<Vec<u64>> = vec![Vec::new(); 3];
    let epochs_of =
        |i: usize, inherited: &[Vec<u64>]| own(fleet.epochs(&format!("n{}", i + 1)), &inherited[i]);
    // Kill each voter in turn mid-run (whichever leads the group is killed
    // in one of the rounds), write through the two left, then start it
    // again as a new process.
    for round in 0..3 {
        let survivors: Vec<usize> = (0..3).filter(|i| *i != round).collect();
        let epochs: Vec<Vec<u64>> = survivors
            .iter()
            .map(|i| epochs_of(*i, &inherited))
            .collect();
        voters[round].as_ref().unwrap().signal("KILL");
        voters[round] = None;
        let killed = Instant::now();
        for i in &survivors {
            let id = format!("kill-{round}-{i}");
            write(voters[*i].as_ref().unwrap(), &id, 60);
            written.push(id);
        }
        eprintln!(
            "round {round}: survivors writing {:?} after the kill",
            killed.elapsed()
        );
        let now: Vec<Vec<u64>> = survivors
            .iter()
            .map(|i| epochs_of(*i, &inherited))
            .collect();
        assert!(
            kept_epochs(&epochs, &now),
            "round {round}: a survivor was revoked: {epochs:?} then {now:?}"
        );
        assert_eq!(
            fleet.fenced(),
            Vec::<String>::new(),
            "round {round}: a fence"
        );
        inherited[round] = fleet.epochs(&format!("n{}", round + 1));
        voters[round] = Some(fleet.start(round));
        write(
            voters[round].as_ref().unwrap(),
            &format!("back-{round}"),
            90,
        );
        written.push(format!("back-{round}"));
    }
    for v in voters.iter().flatten() {
        for id in &written {
            assert!(found(v, id), "{id} lost");
        }
        let nodes = v.call("GET", "/_cat/nodes?h=name", None).text();
        assert!(
            !nodes.contains("n9"),
            "a planted bucket lease was seen: {nodes}"
        );
        for i in 1..=3 {
            assert!(nodes.contains(&format!("n{i}")), "n{i} missing: {nodes}");
        }
    }
}
