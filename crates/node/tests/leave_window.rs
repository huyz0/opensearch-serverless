//! Meter: how many writes fail, and for how long, when a node of three
//! real processes leaves under load, by `SIGTERM` and by `SIGKILL`.
//! Provisional (one machine); run with `LEAVE_METER=1` and read the table.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: a meter over small counts and millisecond spans; an overflow
// panics the test.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

mod suite_rig;

use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use suite_rig::{Cluster, Reply, wait_for};

struct Proc {
    child: Child,
    http: SocketAddr,
}

impl Proc {
    fn signal(&self, name: &str) {
        let _ = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .status();
    }
    fn call(&self, method: &str, target: &str, body: Option<&str>) -> Reply {
        suite_rig::request(self.http, method, target, body.map(str::as_bytes))
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts the node binary `id` on ports it picks itself, and gives it once
/// it answers. The ports are bound by the process, not chosen here first:
/// a port the test picked could be taken by another test before the
/// process binds it, and that process would never answer.
fn spawn(cluster: &Cluster, id: &str, ttl_ms: u64) -> Proc {
    use std::io::BufRead;
    let (endpoint, bucket, region, access, secret) = cluster.store();
    // The process reads its lease lifetime from the register, not the environment.
    cluster.put_setting("serverless.lease.ttl_millis", &ttl_ms.to_string());
    let mut child = Command::new(env!("CARGO_BIN_EXE_oss-node"))
        .env("OSS_NODE_ID", id)
        .env("OSS_STORE", "s3")
        .env("OSS_S3_ENDPOINT", endpoint)
        .env("OSS_S3_BUCKET", bucket)
        .env("OSS_S3_REGION", region)
        .env("OSS_S3_ACCESS_KEY", access)
        .env("OSS_S3_SECRET_KEY", secret)
        .env("OSS_HTTP_ADDR", "127.0.0.1:0")
        .env("OSS_TRANSPORT_ADDR", "127.0.0.1:0")
        .env("OSS_MEMORY_BYTES", "8589934592")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the node binary starts");
    // The address the process prints once it listens; what it says on stderr
    // is kept for the failure message.
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let (tx, rx) = std::sync::mpsc::channel::<SocketAddr>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            if let Some(addr) = line
                .rsplit_once(" listening on ")
                .map(|(_, a)| a.to_owned())
                && let Ok(addr) = addr.trim().parse()
            {
                let _ = tx.send(addr);
            }
        }
    });
    let said = Arc::new(Mutex::new(String::new()));
    {
        let said = Arc::clone(&said);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr)
                .lines()
                .map_while(Result::ok)
            {
                let mut said = said
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                said.push_str(&line);
                said.push('\n');
            }
        });
    }
    // One 30 s budget for listening and then answering, as before.
    let deadline = Instant::now() + Duration::from_secs(30);
    let Ok(http) = rx.recv_timeout(Duration::from_secs(30)) else {
        let exited = child.try_wait().ok().flatten();
        let _ = child.kill();
        let said = said
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        panic!("node {id} did not listen within 30 s (exited: {exited:?}); it said:\n{said}");
    };
    let proc = Proc { child, http };
    while proc.call("GET", "/_cluster/health", None).status != 200 {
        assert!(
            Instant::now() < deadline,
            "node {id} listens and does not answer"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    proc
}

/// One failed write: seconds after the stop, and why.
type Failure = (f64, String);

fn run(mode: &str, ttl_ms: u64) -> (u64, Vec<Failure>) {
    let mut cluster = Cluster::new(ttl_ms, 4, false).expect("a store");
    let _ = &mut cluster;
    let mut procs: Vec<Proc> = ["a", "b", "c"]
        .iter()
        .map(|id| {
            let p = spawn(&cluster, id, ttl_ms);
            std::thread::sleep(Duration::from_millis(500));
            p
        })
        .collect();
    let mut victim = procs.pop().expect("three nodes");
    let all = |p: &[Proc], v: &Proc| {
        p.iter().chain([v]).all(|p| {
            p.call("GET", "/_cluster/health", None)
                .text()
                .contains("\"number_of_nodes\":3")
        })
    };
    let made = procs[0].call(
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":12}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    wait_for("three see three", 60, || all(&procs, &victim));
    // Warm: every survivor can write every shard.
    for i in 0..60 {
        let r = procs[i % 2].call("POST", "/_bulk", Some(&doc(&format!("w{i}"))));
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let sent = Arc::new(AtomicU64::new(0));
    let failures: Arc<Mutex<Vec<Failure>>> = Arc::default();
    let at: Arc<Mutex<Option<Instant>>> = Arc::default();
    let counter = Arc::new(AtomicU64::new(0));
    let acked: Arc<Mutex<Vec<String>>> = Arc::default();
    let slowest = Arc::new(AtomicU64::new(0));
    std::thread::scope(|scope| {
        for t in 0..4usize {
            let (acked, slowest) = (&acked, &slowest);
            let (stop, sent, failures, at, counter) = (&stop, &sent, &failures, &at, &counter);
            let target = &procs[t % 2];
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let n = counter.fetch_add(1, Ordering::Relaxed);
                    let began = Instant::now();
                    let r = target.call("POST", "/_bulk", Some(&doc(&format!("m{n}"))));
                    sent.fetch_add(1, Ordering::Relaxed);
                    slowest.fetch_max(
                        u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
                        Ordering::Relaxed,
                    );
                    let ok = r.status == 200 && r.text().contains("\"errors\":false");
                    if ok {
                        acked.lock().unwrap().push(format!("m{n}"));
                    } else {
                        let since = at
                            .lock()
                            .unwrap()
                            .map_or(-1.0, |s| s.elapsed().as_secs_f64());
                        let text = r.text();
                        let why: String = text.chars().take(420).collect();
                        failures.lock().unwrap().push((since, why));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
        std::thread::sleep(Duration::from_secs(3));
        *at.lock().unwrap() = Some(Instant::now());
        if mode == "flap" {
            // Three kill -9 and restart cycles of the same id.
            for _ in 0..3 {
                victim.signal("KILL");
                let _ = victim.child.wait();
                std::thread::sleep(Duration::from_millis(2_000));
                victim = spawn(&cluster, "c", ttl_ms);
                std::thread::sleep(Duration::from_millis(ttl_ms + 2_000));
            }
        } else if mode == "stall" {
            // A stall shorter than the lease, as a GC pause or a starved CPU.
            victim.signal("STOP");
            std::thread::sleep(Duration::from_millis(ttl_ms * 6 / 10));
            victim.signal("CONT");
            std::thread::sleep(Duration::from_millis(ttl_ms + 5_000));
        } else if mode == "stall_long" {
            // A stall longer than the lease: the node is taken over.
            victim.signal("STOP");
            std::thread::sleep(Duration::from_millis(ttl_ms * 2));
            victim.signal("CONT");
            std::thread::sleep(Duration::from_millis(ttl_ms + 5_000));
        } else if mode == "restart" {
            victim.signal("KILL");
            let _ = victim.child.wait();
            std::thread::sleep(Duration::from_millis(1_000));
            victim = spawn(&cluster, "c", ttl_ms);
            std::thread::sleep(Duration::from_millis(ttl_ms + 5_000));
        } else {
            victim.signal(if mode == "graceful" { "TERM" } else { "KILL" });
            std::thread::sleep(Duration::from_millis(ttl_ms * 2 + 10_000));
        }
        stop.store(true, Ordering::Relaxed);
    });
    let _ = procs[0].call("POST", "/logs/_refresh", None);
    let counted = procs[0]
        .call(
            "POST",
            "/logs/_search",
            Some(r#"{"query":{"match_all":{}},"size":0,"track_total_hits":true}"#),
        )
        .text();
    let have: u64 = counted
        .split_once("\"value\":")
        .map(|(_, r)| {
            r.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|d| d.parse().ok())
        .unwrap_or(0);
    println!(
        "METER   acknowledged={} searchable_docs_incl_60_warm={have}",
        acked.lock().unwrap().len()
    );
    let failures = failures.lock().unwrap().clone();
    (sent.load(Ordering::Relaxed), failures)
}

/// Six real processes, a third of them (two) killed at once, as a zone lost:
/// failed writes, the store requests of the minute after, and each
/// survivor's resident memory before and after.
fn run_zone(ttl_ms: u64) {
    let cluster = Cluster::new(ttl_ms, 4, false).expect("a store");
    let mut procs: Vec<Proc> = ["a", "b", "c", "d", "e", "f"]
        .iter()
        .map(|id| {
            let p = spawn(&cluster, id, ttl_ms);
            std::thread::sleep(Duration::from_millis(400));
            p
        })
        .collect();
    let made = procs[0].call(
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":24}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    wait_for("six see six", 90, || {
        procs.iter().all(|p| {
            p.call("GET", "/_cluster/health", None)
                .text()
                .contains("\"number_of_nodes\":6")
        })
    });
    for i in 0..120 {
        let r = procs[i % 4].call("POST", "/_bulk", Some(&doc(&format!("w{i}"))));
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let rss = |p: &Proc| -> u64 {
        std::fs::read_to_string(format!("/proc/{}/status", p.child.id()))
            .ok()
            .and_then(|t| {
                t.lines()
                    .find(|l| l.starts_with("VmRSS:"))
                    .and_then(|l| l.split_whitespace().nth(1)?.parse().ok())
            })
            .unwrap_or(0)
    };
    let before: Vec<u64> = procs[..4].iter().map(rss).collect();
    let stop = Arc::new(AtomicBool::new(false));
    let counter = Arc::new(AtomicU64::new(0));
    let failures: Arc<Mutex<Vec<f64>>> = Arc::default();
    let at: Arc<Mutex<Option<Instant>>> = Arc::default();
    let gets0 = cluster.sent(oss_blob::S3Op::Get);
    let puts0 = cluster.sent(oss_blob::S3Op::Put);
    let mut at_kill = (0, 0);
    std::thread::scope(|scope| {
        for target in procs.iter().take(4) {
            let (stop, failures, at, counter) = (&stop, &failures, &at, &counter);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let n = counter.fetch_add(1, Ordering::Relaxed);
                    let r = target.call("POST", "/_bulk", Some(&doc(&format!("m{n}"))));
                    if !(r.status == 200 && r.text().contains("\"errors\":false")) {
                        let since = at
                            .lock()
                            .unwrap()
                            .map_or(-1.0, |s| s.elapsed().as_secs_f64());
                        failures.lock().unwrap().push(since);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
        std::thread::sleep(Duration::from_secs(5));
        at_kill = (
            cluster.sent(oss_blob::S3Op::Get),
            cluster.sent(oss_blob::S3Op::Put),
        );
        *at.lock().unwrap() = Some(Instant::now());
        procs[4].signal("KILL");
        procs[5].signal("KILL");
        std::thread::sleep(Duration::from_millis(ttl_ms * 2 + 10_000));
        stop.store(true, Ordering::Relaxed);
    });
    let after = (
        cluster.sent(oss_blob::S3Op::Get),
        cluster.sent(oss_blob::S3Op::Put),
    );
    let _ = procs.split_off(4);
    let f = failures.lock().unwrap().clone();
    let post: Vec<&f64> = f.iter().filter(|s| **s >= 0.0).collect();
    let last = post.iter().map(|s| **s).fold(0.0, f64::max);
    println!(
        "METER mode=zone nodes=6 killed=2 ttl_ms={ttl_ms} failed={} last_s={last:.1} get_before_kill_per_5s={} put_before_kill_per_5s={} get_after={} put_after={} window_s={}",
        post.len(),
        at_kill.0 - gets0,
        at_kill.1 - puts0,
        after.0 - at_kill.0,
        after.1 - at_kill.1,
        ttl_ms * 2 / 1000 + 10,
    );
    println!(
        "METER   survivor_rss_kb before={before:?} after={:?}",
        procs.iter().map(rss).collect::<Vec<_>>()
    );
}

fn doc(id: &str) -> String {
    format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n")
}

#[test]
fn leave_window_meter() {
    if std::env::var_os("LEAVE_METER").is_none() {
        return;
    }
    let ttl: u64 = std::env::var("LEAVE_TTL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let only = std::env::var("LEAVE_MODES").unwrap_or_default();
    if only == "zone" {
        run_zone(ttl);
        return;
    }
    let repeat: usize = std::env::var("LEAVE_REPEAT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    for mode in [
        "graceful",
        "kill9",
        "restart",
        "flap",
        "stall",
        "stall_long",
    ] {
        if !only.is_empty() && !only.contains(mode) {
            continue;
        }
        for _ in 0..repeat {
            let (sent, failures) = run(mode, ttl);
            let after: Vec<&Failure> = failures.iter().filter(|(s, _)| *s >= 0.0).collect();
            let last = after.iter().map(|(s, _)| *s).fold(0.0, f64::max);
            let first = after.iter().map(|(s, _)| *s).fold(f64::MAX, f64::min);
            println!(
                "METER mode={mode} ttl_ms={ttl} sent={sent} failed={} first_s={:.1} last_s={last:.1}",
                after.len(),
                if after.is_empty() { 0.0 } else { first }
            );
            for (s, why) in after.iter().take(3) {
                println!("METER   sample t={s:.1}s {why}");
            }
            // The last failure, so a window that never closes shows its reason.
            if let Some((s, why)) = after.last() {
                println!("METER   last t={s:.1}s {why}");
            }
        }
    }
}

/// A node stopped with SIGTERM under write load fails no client request.
#[test]
fn a_graceful_stop_under_load_fails_no_request() {
    let (sent, failures) = run("graceful", 5_000);
    let after: Vec<&Failure> = failures.iter().filter(|(s, _)| *s >= 0.0).collect();
    assert!(sent > 0, "no load was sent");
    assert!(
        after.is_empty(),
        "{} of {sent} failed: {after:?}",
        after.len()
    );
}
