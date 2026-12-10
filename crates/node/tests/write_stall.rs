//! The write stall after a shard owner stops answering, measured through a
//! survivor with the write hold off: one real `oss-node` process owns a
//! shard and is stopped with SIGSTOP (frozen host) or SIGKILL (process
//! crash), with the lease at 60 s and the heartbeat setting `off` or
//! `verdict`. The stall is the time from the stop to the first write the
//! survivor gets acknowledged. Provisional, emulator, one run each.
//!
//! By hand, for the nodes and the minutes it takes:
//! `cargo test -p oss-node --features reader,writer,coordinator --test
//! write_stall -- --ignored --nocapture`.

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

fn one_doc(id: u32) -> String {
    format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n")
}

/// Seconds from the stop to the first write through a survivor that was
/// acknowledged within 5 s of being sent, and the writes refused; `None` when none came in
/// `give_up`.
fn stall(mode: &str, signal: &str, give_up: Duration) -> (Option<Duration>, u32) {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting("serverless.lease.heartbeat", mode);
    cluster.put_setting("serverless.write.hold_millis", "0");
    // The process starts alone so it is the one that takes the shard.
    let victim = spawn(&cluster, "p1");
    std::thread::sleep(Duration::from_secs(5));
    let made = suite_rig::request(
        victim.http,
        "PUT",
        "/logs",
        Some(br#"{"settings":{"index":{"number_of_shards":1}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let first = suite_rig::request(
        victim.http,
        "POST",
        "/_bulk?refresh=true",
        Some(one_doc(0).as_bytes()),
    );
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(cluster.owner_id("logs", 0).as_deref(), Some("p1"));
    let mut slots = Vec::new();
    for i in 0..WATCHERS {
        slots.push(cluster.add(&format!("n{i}")));
    }
    let total = WATCHERS + 1;
    wait_for("every survivor sees the process", 60, || {
        slots
            .iter()
            .all(|s| cluster.nodes_seen(*s) as usize == total)
    });
    // The heartbeat role is on every lease and in every watcher's view, and
    // pings have run a while, before the stop: two lease times.
    std::thread::sleep(Duration::from_secs(80));
    victim.signal(signal);
    let stopped = Instant::now();
    // A probe is a write sent at its time; one blocked on a frozen owner
    // holds only its own thread, so later probes see the cluster as it is.
    let acked = std::sync::Mutex::new(Vec::<(Duration, Duration)>::new());
    let refused = std::sync::atomic::AtomicU32::new(0);
    std::thread::scope(|scope| {
        let mut id = 1u32;
        while stopped.elapsed() < give_up {
            if acked
                .lock()
                .expect("lock")
                .iter()
                .any(|(_, took)| *took < Duration::from_secs(5))
            {
                break;
            }
            let (cluster, acked, refused) = (&cluster, &acked, &refused);
            let slot = slots[0];
            let at = stopped.elapsed();
            let doc = one_doc(id);
            id = id.saturating_add(1);
            scope.spawn(move || {
                let sent = Instant::now();
                // A connection closed with no answer panics the rig's reader.
                let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let r = cluster.call(slot, "POST", "/_bulk", Some(&doc));
                    r.status == 200 && r.text().contains("\"errors\":false")
                }));
                let took = sent.elapsed();
                let ok = answered.unwrap_or(false);
                eprintln!(
                    "  sent at {at:?}: {} after {took:?}",
                    if ok { "acked" } else { "refused" }
                );
                if ok {
                    acked.lock().expect("lock").push((at, took));
                } else {
                    refused.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            });
            eprintln!(
                "  {at:?}: survivors see {} nodes, lease revoked {:?}, head owner {:?}",
                cluster.nodes_seen(slots[0]),
                cluster.lease_revoked("p1"),
                cluster.owner_id("logs", 0)
            );
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    let first = acked
        .into_inner()
        .expect("lock")
        .into_iter()
        .filter(|(_, took)| *took < Duration::from_secs(5))
        .map(|(at, took)| at.saturating_add(took))
        .min();
    (first, refused.into_inner())
}

fn report(mode: &str, signal: &str) {
    let give_up = Duration::from_secs(130);
    let (first, refused) = stall(mode, signal, give_up);
    eprintln!(
        "stall heartbeat={mode} signal={signal}: first ack after {first:?}, {refused} refused before it"
    );
    assert!(first.is_some(), "no write was acknowledged in {give_up:?}");
}

#[test]
#[ignore = "nine nodes and a minute; run by hand"]
fn the_write_stall_after_a_crash() {
    report("off", "KILL");
}

#[test]
#[ignore = "nine nodes and two minutes; run by hand"]
fn the_write_stall_after_a_freeze_without_heartbeats() {
    report("off", "STOP");
}

#[test]
#[ignore = "nine nodes and two minutes; run by hand"]
fn the_write_stall_after_a_freeze_with_a_verdict() {
    report("verdict", "STOP");
}
