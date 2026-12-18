//! What idle data groups cost a node (`#[cfg(test)]`, ADR 0909 P5,
//! docs/specs/ebs-state-role AC-51): three nodes on the default clocks
//! (100 ms ticks, elections after 10, heartbeats every 2) hold a few
//! hundred idle groups, and the test prints the process CPU and the
//! replica messages sent a second, with quiescing off and on. It measures,
//! it asserts only that quiet groups send next to nothing; run by hand:
//! `cargo test -p oss-node --lib state_role::tests::idle -- --ignored --nocapture`.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use oss_state::Kv;

// Replica and client messages every test link sent, process-wide.
static SENT: AtomicU64 = AtomicU64::new(0);

/// A [`Peer`] that counts what it sends.
pub(super) struct Counted<P>(pub(super) P);

impl<P: Peer> Peer for Counted<P> {
    fn call(
        &self,
        node: &str,
        action: &'static str,
        frame: &oss_transport::actions::state::StateFrame,
        timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        SENT.fetch_add(1, Ordering::Relaxed);
        self.0.call(node, action, frame, timeout)
    }

    fn present(&self, node: &str) -> bool {
        self.0.present(node)
    }
}

// Clocks, lanes and the child cap of every replica the cluster starts.
#[derive(Clone, Copy)]
pub(super) struct Timing {
    pub(super) tick: Duration,
    pub(super) election: u32,
    pub(super) heartbeat: u32,
    pub(super) max_groups: usize,
    pub(super) replica_workers: usize,
    pub(super) replica_queue: usize,
}

impl Default for Timing {
    // Fast clocks for tests; a 16 MiB entry takes a disk a while to sync,
    // so the election timeout (60 ticks of 20 ms) must outlast it.
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(20),
            election: 60,
            heartbeat: 4,
            max_groups: 8,
            replica_workers: 4,
            replica_queue: 64,
        }
    }
}

const GROUPS: u64 = 400;
const FIRST: u64 = 1_000;
const WINDOW: Duration = Duration::from_secs(10);

// User plus system CPU of this process, in clock ticks (100 a second on
// Linux): fields 14 and 15 of /proc/self/stat, counted after the command's
// closing ')'.
fn cpu_ticks() -> u64 {
    use std::io::Read;
    let mut buf = [0_u8; 4_096];
    let mut file = std::fs::File::open("/proc/self/stat").expect("stat");
    let n = file.read(&mut buf).expect("read");
    let text = std::str::from_utf8(&buf[..n]).expect("text");
    let (_, rest) = text.rsplit_once(')').expect("comm");
    let mut fields = rest.split_whitespace().skip(11);
    let mut next = || {
        fields
            .next()
            .and_then(|f| f.parse::<u64>().ok())
            .expect("ticks")
    };
    next().saturating_add(next())
}

fn quiet_children(c: &Cluster) -> usize {
    let mut quiet = 0_usize;
    for m in &c.members {
        for g in FIRST..FIRST.saturating_add(GROUPS) {
            let status = m
                .groups
                .get(g)
                .and_then(|e| e.slot.get())
                .map(|s| s.status());
            if status.is_some_and(|s| s.quiet) {
                quiet = quiet.saturating_add(1);
            }
        }
    }
    quiet
}

fn led(c: &Cluster) -> usize {
    (FIRST..FIRST.saturating_add(GROUPS))
        .filter(|g| {
            c.members.iter().any(|m| {
                m.groups
                    .get(*g)
                    .and_then(|e| e.slot.get())
                    .is_some_and(|s| s.status().leader)
            })
        })
        .count()
}

// Starts the cluster with `quiet` idle ticks, the default clocks and
// `GROUPS` empty data groups on all three nodes, then measures a window.
fn measure(tag: &str, quiet: u32) -> (f64, f64, usize) {
    let timing = Timing {
        tick: Duration::from_millis(100),
        election: 10,
        heartbeat: 2,
        max_groups: usize::try_from(GROUPS).expect("groups").saturating_add(8),
        replica_workers: 6,
        replica_queue: 4_096,
    };
    let mut cluster = Cluster::build(tag, settings(), 0, Config::default().max_bytes, timing);
    cluster.quiet = quiet;
    for i in 0..3 {
        cluster.stop(i);
        cluster.start(i);
    }
    let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
    for g in FIRST..FIRST.saturating_add(GROUPS) {
        for m in &cluster.members {
            let starter = m.starter.as_ref().expect("starter");
            starter
                .start(g, &replicas, Some(&Kv::new(Config::default().max_bytes)))
                .expect("child");
        }
    }
    let until = Instant::now()
        .checked_add(Duration::from_secs(120))
        .expect("deadline");
    while led(&cluster) < usize::try_from(GROUPS).expect("groups") {
        assert!(Instant::now() < until, "only {} groups led", led(&cluster));
        std::thread::sleep(Duration::from_millis(500));
    }
    // Let quiet groups settle: probe, quiesce, and the drivers' long waits.
    std::thread::sleep(Duration::from_secs(10));
    let (cpu, sent) = (cpu_ticks(), SENT.load(Ordering::Relaxed));
    let started = Instant::now();
    std::thread::sleep(WINDOW);
    let secs = started.elapsed().as_secs_f64();
    let cpu = cpu_ticks().saturating_sub(cpu) as f64 / 100.0 / secs;
    let sent = SENT.load(Ordering::Relaxed).saturating_sub(sent) as f64 / secs;
    (cpu, sent, quiet_children(&cluster))
}

#[test]
#[ignore = "a measurement: about a minute and a few thousand threads"]
fn idle_groups_cost_less_when_quiet() {
    let (cpu_on, sent_on, quiet_on) = measure("idle-on", 30);
    let (cpu_off, sent_off, quiet_off) = measure("idle-off", 0);
    println!(
        "{GROUPS} groups x 3 replicas on 3 nodes in one process, {} s window:\n  \
         quiesce off: {cpu_off:.3} CPU cores, {sent_off:.0} messages/s, {quiet_off} replicas quiet\n  \
         quiesce on (30 ticks): {cpu_on:.3} CPU cores, {sent_on:.0} messages/s, {quiet_on} replicas quiet",
        WINDOW.as_secs()
    );
    assert_eq!(quiet_off, 0);
    assert!(sent_on < sent_off / 10.0, "{sent_on} vs {sent_off}");
}
