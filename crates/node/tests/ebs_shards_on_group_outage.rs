//! docs/specs/metadata-on-state AC-44 (ADR 0908 G2c): three voters, each
//! its own process in its own zone, keep the catalog, the leases and the
//! shards' registers on the state group and hold an `ebs` index's copies on
//! their disks. The quorum is lost under writes for less than a lease
//! lifetime and for more: while it is lost no file is deleted from a node's
//! disk or the bucket (a failed read never counts as a gone index or an
//! unnamed file), and once it is back writes resume and every acknowledged
//! document is served by every voter. Past a lease lifetime every lease
//! lapses at once and the writer takes its shard again, a few times while
//! the holders' views catch up: each retake lets go of the writer's own set
//! of the one before, or the retakes fill its disk and the shard never
//! writes again. Times are provisional (one sandbox).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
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

/// Three voters' fixed ports, their shared store and their own disks.
struct Fleet {
    _dir: TempDir,
    root: PathBuf,
    transport: [u16; 3],
}

impl Fleet {
    /// The fleet's directory with the cluster settings every voter reads
    /// at its start: holders confirming copies, the quorum log, zones.
    fn new(tag: &str) -> Self {
        let dir = TempDir::new(tag);
        let root = dir.path().to_owned();
        let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root.join("store")).unwrap());
        let ttl = TTL_MS.to_string();
        let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
        oss_meta::ClusterConfig::new(store, "")
            .unwrap()
            .update(
                &[
                    ("serverless.lease.ttl_millis", Some(ttl.as_str())),
                    (
                        "cluster.routing.allocation.disk.threshold_enabled",
                        Some("false"),
                    ),
                    (
                        "cluster.routing.allocation.awareness.attributes",
                        Some("zone"),
                    ),
                    ("serverless.copies.holder.enabled", Some("true")),
                    ("serverless.copies.confirm_timeout_millis", Some("2000")),
                    // The shortest the node-disk cleanup allows: it runs
                    // during either outage.
                    ("serverless.copies.gc.interval_millis", Some("10000")),
                    ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
                    (
                        "serverless.wal.node_log.quorum.ack_timeout_millis",
                        Some("1000"),
                    ),
                    ("serverless.wal.node_log.quorum.enabled", Some("true")),
                    (
                        "serverless.wal.node_log.quorum.replica.enabled",
                        Some("true"),
                    ),
                ],
                &mut buf,
            )
            .unwrap();
        Self {
            _dir: dir,
            root,
            transport: [(); 3].map(|()| oss_testkit::ports::spare_port()),
        }
    }

    /// Starts voter `i` (0..3) in zone `az<i+1>` and waits until it
    /// answers.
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
            .env("OSS_NODE_ATTR_ZONE", format!("az{}", i + 1))
            .env("OSS_STORE", "fs")
            .env("OSS_FS_ROOT", self.root.join("store"))
            .env("OSS_HTTP_ADDR", http.to_string())
            .env(
                "OSS_TRANSPORT_ADDR",
                format!("127.0.0.1:{}", self.transport[i]),
            )
            .env("OSS_LOCAL_COPY_DIR", self.root.join(format!("copies-{id}")))
            .env("OSS_LOCAL_COPY_BYTES", "16777216")
            .env("OSS_LOCAL_COPY_MAX_EXTENTS", "1000")
            .env("OSS_CLUSTER_SETTINGS_POLL_MS", "100")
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
            .arg("-Eserverless.state.shards.backend=group")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("the node binary starts");
        let mut voter = Voter { child, http };
        assert!(
            until(90, || {
                if let Ok(Some(status)) = voter.child.try_wait() {
                    panic!(
                        "{id} exited at start ({status}):\n{}",
                        self.log_tail(&id, 20)
                    );
                }
                std::net::TcpStream::connect(http).is_ok()
                    && support::try_request(http, "GET", "/_cluster/health", None)
                        .is_some_and(|r| r.status == 200)
            }),
            "{id} never answered:\n{}",
            self.log_tail(&id, 20)
        );
        voter
    }

    /// The three voters, started together: each waits for a quorum.
    fn three(&self) -> Vec<Voter> {
        std::thread::scope(|s| {
            let started: Vec<_> = (0..3).map(|i| s.spawn(move || self.start(i))).collect();
            started.into_iter().map(|t| t.join().unwrap()).collect()
        })
    }

    /// The last `lines` warnings and errors voter `id` logged.
    fn log_tail(&self, id: &str, lines: usize) -> String {
        let Ok(file) = std::fs::File::open(self.root.join(format!("{id}.log"))) else {
            return String::new();
        };
        let mut kept = std::collections::VecDeque::with_capacity(lines);
        for line in std::io::BufRead::lines(std::io::BufReader::new(file)).map_while(Result::ok) {
            if line.contains("WARN") || line.contains("ERROR") {
                if kept.len() == lines {
                    kept.pop_front();
                }
                kept.push_back(line);
            }
        }
        Vec::from(kept).join("\n")
    }

    /// Every file on the voters' disks and in the bucket's `segments/`,
    /// by path; a file being written (`.tmp`, `.part`) is left out.
    fn files(&self) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for top in ["copies-n1", "copies-n2", "copies-n3", "store/segments"] {
            walk(&self.root, &self.root.join(top), &mut found);
        }
        found
    }
}

fn walk(root: &Path, dir: &Path, found: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, found);
            continue;
        }
        let name = path.strip_prefix(root).unwrap().display().to_string();
        if !name.ends_with(".tmp") && !name.ends_with(".part") {
            found.insert(name);
        }
    }
}

/// Whether `check` holds within `secs` seconds, asked every 200 ms.
fn until(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Writes documents 1, 2, ... through `voter` until `stop`, retrying an
/// id until it is acknowledged; the ids acknowledged.
fn write_until(voter: &Voter, stop: &AtomicBool) -> Vec<u32> {
    let mut acked = Vec::new();
    let mut id = 1u32;
    while !stop.load(Ordering::Relaxed) {
        let body = format!(r#"{{"n":{id}}}"#);
        let put = voter.call("PUT", &format!("/kept/_doc/{id}"), Some(&body));
        if (200..300).contains(&put.status) {
            acked.push(id);
            id += 1;
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    acked
}

/// Whether `voter` answers every id of `ids` as found.
fn serves_all(voter: &Voter, ids: &[u32]) -> Result<(), String> {
    for id in ids {
        let got = voter.call("GET", &format!("/kept/_doc/{id}"), None);
        if !got.text().contains(r#""found":true"#) {
            return Err(format!("{id}: {} {}", got.status, got.text()));
        }
    }
    Ok(())
}

/// Starts the voters, makes an `ebs` index (the default with the shards'
/// registers on the group) and writes through n1 throughout; stops n2 and
/// n3 (SIGSTOP: no release, no renewal) for `outage`; checks that no file
/// went away while they were stopped, that n1 is acknowledged again once
/// they are back, and that every voter serves every acknowledged document.
fn quorum_lost_under_writes(tag: &str, outage: Duration) {
    let fleet = Fleet::new(tag);
    let voters = fleet.three();
    assert!(
        until(60, || matches!(
            voters[0]
                .call(
                    "PUT",
                    "/kept",
                    Some(r#"{"settings":{"number_of_shards":1}}"#)
                )
                .status,
            200 | 400
        )),
        "the index was never made"
    );
    let mode = voters[0].call("GET", "/kept/_settings", None).text();
    assert!(mode.contains("ebs"), "not an ebs index: {mode}");
    let stop = AtomicBool::new(false);
    let (acked, held, back) = std::thread::scope(|s| {
        let writer = s.spawn(|| write_until(&voters[0], &stop));
        // The writer's own copy and a holder's on disk before the outage.
        assert!(
            until(60, || ["n1", "n2", "n3"]
                .iter()
                .filter(|id| fleet
                    .files()
                    .iter()
                    .any(|f| f.starts_with(&format!("copies-{id}/extents"))))
                .count()
                >= 2),
            "copies never reached two voters: {:?}",
            fleet.files()
        );
        std::thread::sleep(Duration::from_secs(2));
        voters[1].signal("STOP");
        voters[2].signal("STOP");
        let held = fleet.files();
        std::thread::sleep(outage);
        let kept = fleet.files();
        voters[1].signal("CONT");
        voters[2].signal("CONT");
        let back = Instant::now();
        let gone: Vec<&String> = held.difference(&kept).collect();
        assert!(
            gone.is_empty(),
            "deleted while the quorum was lost: {gone:?}"
        );
        // The writer goes on a little after the voters came back.
        std::thread::sleep(Duration::from_secs(5));
        stop.store(true, Ordering::Relaxed);
        (writer.join().unwrap(), held.len(), back)
    });
    let last = *acked.last().expect("some writes acknowledged");
    // Writes go on after the outage: one more is acknowledged within 60 s
    // of the voters' return.
    let next = last + 1;
    let mut answer = String::new();
    let left = 60u64.saturating_sub(back.elapsed().as_secs());
    let written = until(left, || {
        let put = voters[0].call("PUT", &format!("/kept/_doc/{next}"), Some("{}"));
        answer = format!("{} {}", put.status, put.text());
        (200..300).contains(&put.status)
    });
    assert!(
        written,
        "n1 never acknowledged a write after the outage: {answer}\nn1:\n{}\nn2:\n{}\nn3:\n{}",
        fleet.log_tail("n1", 30),
        fleet.log_tail("n2", 30),
        fleet.log_tail("n3", 30)
    );
    eprintln!(
        "{tag}: {} acknowledged, {held} files kept through the outage, written again {:?} after it",
        acked.len(),
        back.elapsed()
    );
    let mut all = acked;
    all.push(next);
    for v in &voters {
        let mut last_err = String::new();
        assert!(
            until(60, || match serves_all(v, &all) {
                Ok(()) => true,
                Err(e) => {
                    last_err = e;
                    false
                }
            }),
            "a voter misses an acknowledged document: {last_err}"
        );
    }
}

#[test]
fn a_quorum_lost_for_less_than_a_lease_lifetime_deletes_nothing_and_loses_no_write() {
    quorum_lost_under_writes("shards-outage-short", Duration::from_millis(TTL_MS / 3));
}

#[test]
fn a_quorum_lost_for_longer_than_a_lease_lifetime_deletes_nothing_and_loses_no_write() {
    quorum_lost_under_writes("shards-outage-long", Duration::from_millis(TTL_MS + 5_000));
}
