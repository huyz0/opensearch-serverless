//! What quiescing costs groups that are written now and then, and how a
//! crashed leader is replaced (`#[cfg(test)]`, ADR 0909 P5/P8,
//! docs/specs/ebs-state-role AC-51): three nodes on the default clocks with
//! the watchdog on. Measurements, run by hand:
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
const WINDOW: Duration = Duration::from_secs(40);
// Each measurement is repeated this many times.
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
    let started = Instant::now();
    let op = Request::Op(Op::Create {
        key: key.to_owned(),
        value: b"v".to_vec(),
        rand: 1,
    });
    let reply = groups.exchange(group, &op);
    matches!(reply, Some(Reply::Swap(_))).then(|| started.elapsed())
}

fn pct(sorted: &[Duration], p: usize) -> Duration {
    let at = sorted.len().saturating_mul(p) / 100;
    sorted[at.min(sorted.len().saturating_sub(1))]
}

// Writes each of `GROUPS` groups every 1 to 12 s (a fixed pseudo-random
// pace) for the window: CPU cores, messages/s, write p50/p99/max.
fn churn(tag: &str, quiet: u32) -> (f64, f64, Duration, Duration, Duration, usize) {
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
    while started.elapsed() < WINDOW {
        let now = Instant::now();
        for (g, due) in next.iter_mut().enumerate() {
            if *due <= now {
                seq = seq.wrapping_add(1);
                match create(&writer, FIRST.saturating_add(g as u64), &format!("k{seq}")) {
                    Some(t) => took.push(t),
                    None => failed += 1,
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
    (
        (cpu_secs() - cpu) / secs,
        (sent() - msgs) as f64 / secs,
        pct(&took, 50),
        pct(&took, 99),
        *took.last().expect("writes"),
        failed,
    )
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn sporadic_writes_with_quiescing_off_and_on() {
    for run in 0..RUNS {
        for quiet in [0_u32, 30, 50] {
            let (cpu, msgs, p50, p99, max, failed) = churn(&format!("churn-{quiet}-{run}"), quiet);
            println!(
                "run {run}: {GROUPS} groups, each written every 1-12 s, quiesce_ticks {quiet}: \
                 {cpu:.3} cores, {msgs:.0} messages/s, write p50 {p50:?} p99 {p99:?} max \
                 {max:?}, {failed} failed"
            );
        }
    }
}

// How node 0 goes.
#[derive(Clone, Copy, Debug)]
enum Loss {
    // Its lease leaves the fleet view at once.
    LeaseGone,
    // The process died before its lease expired: connections are refused.
    Refused,
    // Its state groups stopped while the process still answers (each call
    // is turned away busy), its lease live.
    Stalled,
}

// Stops node 0 as `loss` says and times, with no call, until every group
// it led has another leader; each group is then written once, timing the
// first write.
fn failover(tag: &str, quiet: u32, loss: Loss) -> (Option<Duration>, Duration, usize) {
    let groups = 30;
    let (mut cluster, _dogs) = boot(tag, quiet, groups);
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
    let started = Instant::now();
    cluster.stop(0);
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
    }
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
        match create(&rest, *g, "b") {
            Some(t) => worst = worst.max(t),
            None => failed += 1,
        }
    }
    (elected, worst, failed)
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn a_crashed_leader_is_replaced_with_quiescing_off_and_on() {
    for run in 0..RUNS {
        for loss in [Loss::LeaseGone, Loss::Refused, Loss::Stalled] {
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
