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
const WINDOW: Duration = Duration::from_secs(30);

fn client(c: &Cluster) -> super::super::NodeGroups {
    super::super::NodeGroups::new(
        c.names.clone(),
        link(&c.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    )
}

fn create(groups: &super::super::NodeGroups, group: u64, key: &str) -> Duration {
    let started = Instant::now();
    let op = Request::Op(Op::Create {
        key: key.to_owned(),
        value: b"v".to_vec(),
        rand: 1,
    });
    let reply = groups.exchange(group, &op);
    assert!(matches!(reply, Some(Reply::Swap(_))), "{reply:?}");
    started.elapsed()
}

fn pct(sorted: &[Duration], p: usize) -> Duration {
    let at = sorted.len().saturating_mul(p) / 100;
    sorted[at.min(sorted.len().saturating_sub(1))]
}

// Writes each of `GROUPS` groups every 1 to 5 s (a fixed pseudo-random
// pace) for the window: CPU cores, messages/s, write p50/p99/max.
fn churn(tag: &str, quiet: u32) -> (f64, f64, Duration, Duration, Duration) {
    let (cluster, _dogs) = boot(tag, quiet, GROUPS);
    let writer = client(&cluster);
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
        create(&writer, FIRST.saturating_add(g), "warm");
    }
    std::thread::sleep(Duration::from_secs(5));
    let (cpu, msgs, started) = (cpu_secs(), sent(), Instant::now());
    let mut took = Vec::new();
    while started.elapsed() < WINDOW {
        let now = Instant::now();
        for (g, due) in next.iter_mut().enumerate() {
            if *due <= now {
                seq = seq.wrapping_add(1);
                took.push(create(
                    &writer,
                    FIRST.saturating_add(g as u64),
                    &format!("k{seq}"),
                ));
                let pause = seq.wrapping_mul(2_654_435_761) % 4_000 + 1_000;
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
    )
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn sporadic_writes_with_quiescing_off_and_on() {
    for quiet in [0_u32, 30, 50] {
        let (cpu, msgs, p50, p99, max) = churn(&format!("churn-{quiet}"), quiet);
        println!(
            "{GROUPS} groups, each written every 1-5 s, quiesce_ticks {quiet}: {cpu:.3} cores, \
             {msgs:.0} messages/s, write p50 {p50:?} p99 {p99:?} max {max:?}"
        );
    }
}

// Stops node 0 and times, with no call, until every group it led has
// another leader; with `lease_gone` its lease leaves the fleet view at
// once, else it stays (a crash before the lease expires) and each group
// is then written once, timing the first write.
fn failover(tag: &str, quiet: u32, lease_gone: bool) -> (Option<Duration>, Duration) {
    let groups = 30;
    let (mut cluster, _dogs) = boot(tag, quiet, groups);
    let writer = client(&cluster);
    for g in 0..groups {
        create(&writer, FIRST.saturating_add(g), "a");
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
    let started = Instant::now();
    cluster.stop(0);
    if lease_gone {
        cluster.addresses.lock().unwrap()[0] = None;
    }
    let mut elected = None;
    while started.elapsed() < Duration::from_secs(15) {
        if led.iter().all(|g| (1..3).any(|i| leads(&cluster, i, *g))) {
            elected = Some(started.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut worst = Duration::ZERO;
    let rest = client(&cluster);
    for g in &led {
        worst = worst.max(create(&rest, *g, "b"));
    }
    (elected, worst)
}

#[test]
#[ignore = "a measurement: a few minutes"]
fn a_crashed_leader_is_replaced_with_quiescing_off_and_on() {
    for (quiet, gone) in [(0_u32, true), (30, true), (0, false), (30, false)] {
        let (elected, first) = failover(&format!("fail-{quiet}-{gone}"), quiet, gone);
        println!(
            "quiesce_ticks {quiet}, lease gone at once {gone}: new leaders with no call after \
             {elected:?}; slowest first write after {first:?}"
        );
    }
}
