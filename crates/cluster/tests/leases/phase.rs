//! Lease reads of an idle fleet whose nodes tick at spread phases, the
//! digest at its usual pace and twice a period (docs/specs/zone-loss-takeover
//! Z21).

use std::collections::BTreeMap;

use oss_blob::S3Op;
use oss_cluster::LeaseConfig;

use oss_testkit::budget;

use crate::{Fleet, lease};

/// One renewal and refresh period, a third of the lifetime.
const PERIOD: i64 = 20_000;

/// The lease thread's tick.
const TICK: i64 = 5_000;

/// What an idle hour cost.
#[derive(Debug, Default)]
struct Hour {
    /// Reads by key.
    reads: BTreeMap<String, u64>,
    /// PUTs of any kind (renewals and digest writes).
    puts: u64,
}

impl Hour {
    fn reads(&self) -> u64 {
        self.reads.values().sum()
    }

    fn lease_reads(&self, id: &str) -> u64 {
        self.reads
            .iter()
            .filter(|(k, _)| k.ends_with(&format!("lease-{id}")))
            .map(|(_, c)| c)
            .sum()
    }
}

fn reads_by_key(f: &Fleet) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for (_, k, c) in f.store.read_counts() {
        *m.entry(k).or_default() += c;
    }
    m
}

/// An idle hour of `n` nodes with 60 s leases, node `i` ticking every 5 s at
/// phase `i * PERIOD / n`: renewing and refreshing once a period, and
/// refreshing at a tick between when its digest is due. The digest goes
/// twice a period from `fast_min` live members (0 never).
fn hour(n: usize, fast_min: usize) -> Hour {
    hour_shifted(n, fast_min, &|_| 0)
}

/// [`hour`] with node `i` renewing `shift(i)` ticks after its refresh in
/// each period (0 to 3), as a node does once a renewal it asked for
/// between periods (a change of heartbeat mode) has moved its renewals off
/// the tick of its refreshes.
fn hour_shifted(n: usize, fast_min: usize, shift: &dyn Fn(usize) -> i64) -> Hour {
    let f = Fleet::new();
    let cfg = LeaseConfig {
        ttl_millis: 60_000,
        max_members: 128,
        conditional_deletes: false,
    };
    let names: Vec<String> = (0..n).map(|i| format!("n{i:04}")).collect();
    let nodes: Vec<_> = names.iter().map(|_| f.node_with(cfg)).collect();
    for node in &nodes {
        node.set_digest_fast_min_members(fast_min);
    }
    for (node, id) in nodes.iter().zip(&names) {
        node.renew(&lease(id)).unwrap();
    }
    for node in &nodes {
        node.refresh().unwrap();
    }
    let before = reads_by_key(&f);
    let puts = f.count(S3Op::Put);
    let start = f.clock.now();
    let mut ticks: Vec<(i64, usize)> = Vec::new();
    for i in 0..n {
        let phase = i64::try_from(i).unwrap() * PERIOD / i64::try_from(n).unwrap();
        let mut t = phase + TICK;
        while t <= 3_600_000 {
            ticks.push((t, i));
            t += TICK;
        }
    }
    ticks.sort_unstable();
    for (t, i) in ticks {
        f.clock.advance(start + t - f.clock.now());
        let since = t - i64::try_from(i).unwrap() * PERIOD / i64::try_from(n).unwrap();
        let periodic = since % PERIOD == 0;
        if (since / TICK) % (PERIOD / TICK) == shift(i) {
            nodes[i].renew(&lease(&names[i])).unwrap();
        }
        if periodic || nodes[i].digest_due() {
            nodes[i].refresh().unwrap();
        }
    }
    let mut reads = reads_by_key(&f);
    for (k, c) in &mut reads {
        *c -= before.get(k).copied().unwrap_or(0);
    }
    Hour {
        reads,
        puts: f.count(S3Op::Put) - puts,
    }
}

#[test]
fn below_the_fast_pace_the_writer_reads_every_lease_each_period_and_readers_read_more() {
    let usual = hour(12, 0);
    // The writer reads each lease once a period; owners just after it in
    // phase are read again by readers whose copy from the digest ran down.
    assert!(usual.lease_reads("n0011") <= 190, "{usual:?}");
    assert!(usual.lease_reads("n0001") > 360, "{usual:?}");
}

#[test]
fn at_the_fast_pace_no_reader_reads_a_lease_and_the_writer_one_a_period() {
    let n = 12;
    let usual = hour(n, 0);
    let fast = hour(n, n);
    // The writer reads each lease once a period, and readers none; an owner
    // that renews at the very millisecond of a digest write, after it, is
    // read twice a period.
    let twice = (1..n)
        .map(|i| fast.lease_reads(&format!("n{i:04}")))
        .inspect(|reads| assert!(*reads <= 370, "{fast:?}"))
        .filter(|reads| *reads > 190)
        .count();
    assert!(twice <= 1, "{fast:?}");
    assert!(
        fast.reads() < usual.reads(),
        "{} {}",
        fast.reads(),
        usual.reads()
    );
    // One digest write more a period: 180 an hour.
    assert_eq!(fast.puts - usual.puts, 180, "{fast:?} {usual:?}");
    let twenty = (hour(20, 0), hour(20, 20));
    let detail = format!("usual {:?}, fast {:?}", twenty.0, twenty.1);
    budget::check(
        "lease.digest_fast.idle_hour.gets",
        twenty.1.reads(),
        &detail,
    );
    budget::check(
        "lease.digest_fast.idle_hour_extra.puts",
        twenty.1.puts - twenty.0.puts,
        &detail,
    );
    // A fleet smaller than the threshold keeps the usual pace.
    let below = hour(n, n + 1);
    assert_eq!(below.reads(), usual.reads());
    assert_eq!(below.puts, usual.puts);
}

#[test]
#[ignore = "a measurement: prints reads and PUTs an hour"]
fn measure_lease_reads_with_spread_phases() {
    for n in [12, 14, 16, 18, 20, 24, 50, 100] {
        let (usual, fast) = (hour(n, 0), hour(n, n));
        println!(
            "n={n} usual reads {} puts {} | fast reads {} puts {}",
            usual.reads(),
            usual.puts,
            fast.reads(),
            fast.puts
        );
    }
}

#[test]
#[ignore = "a measurement: prints reads an hour with renewals moved off the refresh tick"]
fn measure_lease_reads_with_renewals_moved_off_the_refresh() {
    for n in [12, 20] {
        let moved = |i: usize| i64::try_from(i * 7 % 4).unwrap();
        for fast_min in [0, n] {
            let (same, off) = (hour(n, fast_min), hour_shifted(n, fast_min, &moved));
            println!(
                "n={n} fast_min={fast_min}: renewals on the refresh tick {} reads, moved {} reads",
                same.reads(),
                off.reads()
            );
        }
    }
}
