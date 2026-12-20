//! What quiescing costs groups that are written now and then, and how a
//! crashed leader is replaced (`#[cfg(test)]`, ADR 0909 P5/P8,
//! docs/specs/ebs-state-role AC-51), and a soak that every group stays led
//! under steady writes: three nodes on the default clocks with the watchdog
//! on. Measurements, run by hand:
//! `cargo test --release -p oss-node --lib state_role::tests::churn -- --ignored --nocapture --test-threads 1`.
// ARITH: test times and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_state::Op;
use oss_state::command::Reply;
use oss_state::ranges::Groups;
use oss_state::wire::Request;

use super::idle::{FIRST, boot, cpu_secs, sent};
use super::*;

const GROUPS: u64 = 100;
// How long writes are measured, and how many times: about 2,000 writes
// a run.
const WINDOW: Duration = Duration::from_secs(120);
const WRITE_RUNS: usize = 5;
// Each failover is repeated this many times.
const RUNS: usize = 3;

// A client on the default settings, as a node's own.
fn client(c: &Cluster) -> super::super::NodeGroups {
    client_with(c, ClientSettings::default())
}

// A patient client for the writes before a measurement, while a cluster
// that just booted still elects its groups' first leaders.
fn patient(c: &Cluster) -> super::super::NodeGroups {
    client_with(
        c,
        ClientSettings {
            deadline: Duration::from_secs(30),
            attempt: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    )
}

fn client_with(c: &Cluster, settings: ClientSettings) -> super::super::NodeGroups {
    super::super::NodeGroups::new(
        c.names.clone(),
        link(&c.addresses, &identity("client", "ec")),
        settings,
    )
}

// The time a create took, or none when it failed.
fn create(groups: &super::super::NodeGroups, group: u64, key: &str) -> Option<Duration> {
    try_create(groups, group, key).ok()
}

// The time a create took, or what came back instead and when.
fn try_create(
    groups: &super::super::NodeGroups,
    group: u64,
    key: &str,
) -> Result<Duration, (Option<Reply>, Duration)> {
    let started = Instant::now();
    let op = Request::Op(Op::Create {
        key: key.to_owned(),
        value: b"v".to_vec(),
        rand: 1,
    });
    match groups.exchange(group, &op) {
        Some(Reply::Swap(_)) => Ok(started.elapsed()),
        other => Err((other, started.elapsed())),
    }
}

fn pct(sorted: &[Duration], p: usize) -> Duration {
    let at = sorted.len().saturating_mul(p) / 100;
    sorted[at.min(sorted.len().saturating_sub(1))]
}

// Writes each of `GROUPS` groups every 1 to 12 s (a fixed pseudo-random
// pace) for the window: CPU cores, messages/s, write p50/p99/max, writes,
// failed writes, and every write's time, sorted.
fn churn(tag: &str, quiet: u32) -> Churned {
    churn_for(tag, quiet, WINDOW)
}

type Churned = (
    f64,
    f64,
    Duration,
    Duration,
    Duration,
    usize,
    usize,
    Vec<Duration>,
);

fn churn_for(tag: &str, quiet: u32, window: Duration) -> Churned {
    let (cluster, _dogs) = boot(tag, quiet, GROUPS);
    let (warm, writer) = (patient(&cluster), client(&cluster));
    let mut next: Vec<Instant> = (0..GROUPS)
        .map(|g| {
            Instant::now()
                .checked_add(Duration::from_millis(g.wrapping_mul(7_919) % 5_000))
                .expect("a time")
        })
        .collect();
    let mut seq = 0_u64;
    // Warm the clients' leader hints, then measure.
    for g in 0..GROUPS {
        assert!(create(&warm, FIRST.saturating_add(g), "warm").is_some());
        // The measured client learns each group's leader too.
        let _ = create(&writer, FIRST.saturating_add(g), "warm2");
    }
    std::thread::sleep(Duration::from_secs(5));
    let (cpu, msgs, started) = (cpu_secs(), sent(), Instant::now());
    let (mut took, mut failed) = (Vec::new(), 0_usize);
    while started.elapsed() < window {
        let now = Instant::now();
        for (g, due) in next.iter_mut().enumerate() {
            if *due <= now {
                seq = seq.wrapping_add(1);
                match try_create(&writer, FIRST.saturating_add(g as u64), &format!("k{seq}")) {
                    Ok(t) => took.push(t),
                    Err((reply, after)) => {
                        println!(
                            "group {}: {reply:?} after {after:?} at {:?}",
                            FIRST.saturating_add(g as u64),
                            started.elapsed()
                        );
                        failed += 1;
                        // What each replica says of the first failing group.
                        if failed == 1 {
                            let g = FIRST.saturating_add(g as u64);
                            for (i, m) in cluster.members.iter().enumerate() {
                                let st = m
                                    .groups
                                    .get(g)
                                    .and_then(|e| e.slot.get())
                                    .map(|s| s.status());
                                println!("  node {i} group {g}: {st:?}");
                            }
                        }
                    }
                }
                let pause = seq.wrapping_mul(2_654_435_761) % 11_000 + 1_000;
                *due = Instant::now()
                    .checked_add(Duration::from_millis(pause))
                    .expect("a time");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let secs = started.elapsed().as_secs_f64();
    took.sort_unstable();
    let writes = took.len();
    (
        (cpu_secs() - cpu) / secs,
        (sent() - msgs) as f64 / secs,
        pct(&took, 50),
        pct(&took, 99),
        *took.last().expect("writes"),
        writes,
        failed,
        took,
    )
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn sporadic_writes_with_quiescing_off_and_on() {
    // Every write of every run, a setting each.
    let mut pooled = [Vec::new(), Vec::new()];
    for run in 0..WRITE_RUNS {
        for (at, quiet) in [0_u32, 30].into_iter().enumerate() {
            let (cpu, msgs, p50, p99, max, writes, failed, took) =
                churn(&format!("churn-{quiet}-{run}"), quiet);
            pooled[at].extend(took);
            println!(
                "run {run}: {GROUPS} groups, each written every 1-12 s, quiesce_ticks {quiet}: \
                 {cpu:.3} cores, {msgs:.0} messages/s, {writes} writes p50 {p50:?} p99 {p99:?} \
                 max {max:?}, {failed} failed"
            );
        }
    }
    for (took, quiet) in pooled.iter_mut().zip([0_u32, 30]) {
        took.sort_unstable();
        println!(
            "pooled, quiesce_ticks {quiet}: {} writes p50 {:?} p99 {:?} max {:?}",
            took.len(),
            pct(took, 50),
            pct(took, 99),
            took.last()
        );
    }
}

// How node 0 goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loss {
    // Its lease leaves the fleet view at once.
    LeaseGone,
    // The process died before its lease expired: connections are refused.
    Refused,
    // Its state groups stopped while the process still answers (each call
    // is turned away busy), its lease live.
    Stalled,
    // The host is gone with its lease live and its address answers
    // nothing: connections open (the kernel's backlog) and no byte ever
    // comes back, so each call to it runs out its attempt.
    Blackholed,
    // The host stops answering with its connections open: the client's
    // pooled socket to it, and any opened later, get no byte back.
    Frozen,
}

// Stops node 0 as `loss` says and times, with no call, until every group
// it led has another leader; each group is then written once, timing the
// first write.
fn failover(tag: &str, quiet: u32, loss: Loss) -> (Option<Duration>, Duration, usize) {
    let (mut cluster, _dogs, led, rest) = before_loss(tag, quiet);
    let started = Instant::now();
    let _hole = lose(&mut cluster, loss);
    let leads = |c: &Cluster, i: usize, g: u64| {
        c.members[i]
            .groups
            .get(g)
            .and_then(|e| e.slot.get())
            .is_some_and(|s| s.status().leader)
    };
    let mut elected = None;
    while started.elapsed() < Duration::from_secs(15) {
        if led.iter().all(|g| (1..3).any(|i| leads(&cluster, i, *g))) {
            elected = Some(started.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (mut worst, mut failed) = (Duration::ZERO, 0_usize);
    for g in &led {
        match try_create(&rest, *g, "b") {
            Ok(t) => worst = worst.max(t),
            Err((reply, after)) => {
                println!("group {g}: {reply:?} after {after:?}");
                failed += 1;
            }
        }
    }
    (elected, worst, failed)
}

// Stops node 0 as `loss` says and at that moment writes each group it led
// once, all at once, as clients already sending would: the time from the
// loss to each group's first write, or none for a write that failed.
fn from_the_crash(tag: &str, quiet: u32, loss: Loss) -> Vec<Option<Duration>> {
    let (mut cluster, _dogs, led, rest) = before_loss(tag, quiet);
    // Frozen: the client reaches node 0 through a proxy, and has a socket
    // open there from a read of each group it leads.
    let proxy = (loss == Loss::Frozen).then(|| {
        let to = cluster.addresses.lock().unwrap()[0].expect("an address");
        let proxy = frozen::Frozen::start(to);
        cluster.addresses.lock().unwrap()[0] = Some(proxy.address);
        for g in &led {
            let get = Request::Query(oss_state::command::Query::Get { key: "a".into() });
            assert!(rest.exchange(*g, &get).is_some());
        }
        proxy
    });
    let started = Instant::now();
    let _hole = match &proxy {
        Some(p) => {
            p.freeze();
            cluster.stop(0);
            None
        }
        None => lose(&mut cluster, loss),
    };
    std::thread::scope(|s| {
        let calls: Vec<_> = led
            .iter()
            .map(|g| {
                let rest = &rest;
                s.spawn(move || match try_create(rest, *g, "b") {
                    Ok(_) => Some(started.elapsed()),
                    Err((reply, after)) => {
                        println!("group {g}: {reply:?} after {after:?}");
                        None
                    }
                })
            })
            .collect();
        calls.into_iter().map(|c| c.join().ok().flatten()).collect()
    })
}

// A cluster of 30 written groups with quiet idle ticks, let settle; the
// groups node 0 leads; a client that has read the pool.
fn before_loss(
    tag: &str,
    quiet: u32,
) -> (
    Cluster,
    Vec<super::super::Watchdog>,
    Vec<u64>,
    super::super::NodeGroups,
) {
    let groups = 30;
    let (cluster, dogs) = boot(tag, quiet, groups);
    let warm = patient(&cluster);
    for g in 0..groups {
        assert!(create(&warm, FIRST.saturating_add(g), "a").is_some());
    }
    std::thread::sleep(Duration::from_secs(8));
    let leads = |c: &Cluster, i: usize, g: u64| {
        c.members[i]
            .groups
            .get(g)
            .and_then(|e| e.slot.get())
            .is_some_and(|s| s.status().leader)
    };
    let led: Vec<u64> = (FIRST..FIRST + groups)
        .filter(|g| leads(&cluster, 0, *g))
        .collect();
    // The measured client has read the pool before the loss (this cluster
    // runs no group 1, so a first read would wait out half a call).
    let rest = client(&cluster);
    if let Some(g) = (FIRST..FIRST + groups).find(|g| !led.contains(g)) {
        assert!(create(&rest, g, "pool").is_some());
    }
    (cluster, dogs, led, rest)
}

// Stops node 0 as `loss` says; a listener to hold while a blackholed
// address must stay open.
fn lose(cluster: &mut Cluster, loss: Loss) -> Option<std::net::TcpListener> {
    cluster.stop(0);
    let mut hole = None;
    match loss {
        Loss::LeaseGone => cluster.addresses.lock().unwrap()[0] = None,
        Loss::Refused => {
            // A port nothing listens on.
            let closed = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|l| l.local_addr())
                .expect("a port");
            cluster.addresses.lock().unwrap()[0] = Some(closed);
        }
        Loss::Stalled => {}
        Loss::Blackholed => {
            // Listening, never accepting: held until the measurement ends.
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
            cluster.addresses.lock().unwrap()[0] = Some(listener.local_addr().expect("an address"));
            hole = Some(listener);
        }
        // `from_the_crash` freezes its proxy itself.
        Loss::Frozen => {}
    }
    hole
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn a_crashed_leader_is_replaced_with_quiescing_off_and_on() {
    for run in 0..RUNS {
        for loss in [
            Loss::LeaseGone,
            Loss::Refused,
            Loss::Stalled,
            Loss::Blackholed,
        ] {
            for quiet in [0_u32, 30, 50] {
                let (elected, first, failed) =
                    failover(&format!("fail-{quiet}-{loss:?}-{run}"), quiet, loss);
                println!(
                    "run {run}: quiesce_ticks {quiet}, {loss:?}: new leaders with no call after \
                     {elected:?}; slowest first write {first:?}, {failed} failed"
                );
            }
        }
    }
}

// Steady writes for long enough that every group sees a few hundred
// thousand replica messages between the nodes. While the rig signed with
// a frozen clock no nonce left the transport's replay cache, which filled
// after about 300 thousand messages and then refused every signed message:
// groups were left with every replica a pre-candidate that never wins.
#[test]
#[ignore = "a measurement, about 6 minutes; held a full replay cache"]
fn steady_writes_keep_every_group_led() {
    for quiet in [0_u32, 30] {
        let r = churn_for(&format!("steady-{quiet}"), quiet, Duration::from_secs(330));
        println!(
            "quiesce_ticks {quiet}, 330 s: {:?}",
            (r.0, r.1, r.2, r.3, r.4, r.5, r.6)
        );
        assert_eq!(r.6, 0, "quiesce_ticks {quiet}: writes failed");
    }
}

// Each led group written at the moment of the loss, quiescing off and at
// 30 ticks, `CRASH_RUNS` runs: the time from the loss to the first write.
const CRASH_RUNS: usize = 10;

#[test]
#[ignore = "a measurement: about half an hour"]
fn first_writes_timed_from_the_crash_with_quiescing_off_and_on() {
    for loss in [Loss::Refused, Loss::Stalled, Loss::Blackholed, Loss::Frozen] {
        for quiet in [0_u32, 30] {
            let mut took = Vec::new();
            let mut failed = 0_usize;
            for run in 0..CRASH_RUNS {
                for t in from_the_crash(&format!("crash-{quiet}-{loss:?}-{run}"), quiet, loss) {
                    match t {
                        Some(t) => took.push(t),
                        None => failed += 1,
                    }
                }
            }
            took.sort_unstable();
            println!(
                "{loss:?}, quiesce_ticks {quiet}, {CRASH_RUNS} runs: {} writes p50 {:?} p99 {:?} \
                 max {:?}, {failed} failed",
                took.len(),
                pct(&took, 50),
                pct(&took, 99),
                took.last()
            );
        }
    }
}

// The silent host alone, `CRASH_RUNS` runs a setting, as `failover` does.
#[test]
#[ignore = "a measurement: about fifteen minutes"]
fn a_silent_host_fails_no_write_with_quiescing_off_and_on() {
    for quiet in [0_u32, 30] {
        let mut failed = 0_usize;
        let mut worst = Duration::ZERO;
        for run in 0..CRASH_RUNS {
            let (_, first, f) = failover(&format!("silent-{quiet}-{run}"), quiet, Loss::Blackholed);
            failed += f;
            worst = worst.max(first);
        }
        println!(
            "silent host, quiesce_ticks {quiet}, {CRASH_RUNS} runs: slowest first write {worst:?}, {failed} failed"
        );
    }
}

#[path = "frozen.rs"]
mod frozen;
