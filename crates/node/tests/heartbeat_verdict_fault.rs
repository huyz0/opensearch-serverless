//! docs/specs/lease-heartbeat AC-1, with real nodes: a node that is a real
//! process stopped with SIGSTOP (its host answers TCP, nothing answers
//! pings) is judged dead by its peers' heartbeats and leaves their view
//! well before its 60 s lease would expire. With the setting `off` the same
//! stop is seen only when the lease runs out.
//!
//! By hand, for the nodes and the minute it takes:
//! `cargo test -p oss-node --features reader,writer,coordinator --test
//! heartbeat_verdict_fault -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]

mod suite_rig;

use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

/// The lease lifetime: the time a stopped node would take to be seen with no
/// heartbeats.
const TTL_MS: u64 = 60_000;
/// In-process nodes that watch, and probe through, each other.
const WATCHERS: usize = 8;

struct Proc {
    child: Child,
    http: SocketAddr,
}

impl Proc {
    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .status()
            .expect("kill runs");
        assert!(status.success(), "kill -{name} failed");
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .arg("-CONT")
            .arg(self.child.id().to_string())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("an address")
        .port()
}

fn spawn(cluster: &Cluster, id: &str) -> Proc {
    let (endpoint, bucket, region, access, secret) = cluster.store();
    let http: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().expect("addr");
    let child = Command::new(env!("CARGO_BIN_EXE_oss-node"))
        .env("OSS_NODE_ID", id)
        .env("OSS_STORE", "s3")
        .env("OSS_S3_ENDPOINT", endpoint)
        .env("OSS_S3_BUCKET", bucket)
        .env("OSS_S3_REGION", region)
        .env("OSS_S3_ACCESS_KEY", access)
        .env("OSS_S3_SECRET_KEY", secret)
        .env("OSS_HTTP_ADDR", http.to_string())
        .env("OSS_TRANSPORT_ADDR", format!("127.0.0.1:{}", free_port()))
        .env("OSS_MEMORY_BYTES", "8589934592")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the node binary starts");
    Proc { child, http }
}

/// How long after the stop the watchers see one node fewer, with the
/// heartbeat setting at `mode`.
fn seen_after(mode: &str, give_up: Duration) -> Option<Duration> {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting("serverless.lease.heartbeat", mode);
    for i in 0..WATCHERS {
        cluster.add(&format!("n{i}"));
    }
    let victim = spawn(&cluster, "p1");
    let total = WATCHERS + 1;
    wait_for("every watcher sees the process", 60, || {
        wait_ready(&victim);
        (0..WATCHERS).all(|s| cluster.nodes_seen(s) as usize == total)
    });
    // The heartbeat role is on every lease and in every watcher's view, and pings
    // have run a while, before the stop: two lease times.
    std::thread::sleep(Duration::from_secs(80));
    victim.signal("STOP");
    let stopped = Instant::now();
    let mut seen = None;
    while stopped.elapsed() < give_up {
        if (0..WATCHERS).all(|s| cluster.nodes_seen(s) as usize == total - 1) {
            seen = Some(stopped.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    seen
}

fn wait_ready(victim: &Proc) {
    let _ = std::net::TcpStream::connect(victim.http);
}

#[test]
#[ignore = "nine nodes and a few minutes; run by hand"]
fn a_stopped_process_leaves_the_view_before_its_lease_runs_out_when_heartbeats_judge() {
    let with = seen_after("verdict", Duration::from_secs(50));
    eprintln!("heartbeat verdict: seen gone after {with:?}");
    let off = seen_after("off", Duration::from_secs(50));
    eprintln!("heartbeat off: seen gone after {off:?}");
    assert!(
        off.is_none(),
        "with heartbeats off a 60 s lease is not seen gone in 50 s"
    );
    let with = with.expect("the verdict removed the node");
    assert!(with < Duration::from_secs(45), "{with:?}");
}
