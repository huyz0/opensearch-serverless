//! docs/specs/lease-heartbeat, request budget: a round of a watcher's pings
//! makes no S3 request, because a ping goes node to node over the transport
//! and reads the view the node already holds.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::lease::heartbeat::{HEARTBEAT_ROLE, Mode, watchers};
use oss_cluster::lease::verdict::Probe;
use oss_cluster::lease::{LeaseClock, LeaseConfig, Membership};
use oss_format::NodeLease;
use oss_node::boot::heartbeat::decide::Judge;
use oss_node::boot::heartbeat::ping::{Ping, Pinger};
use oss_transport::actions::lease::HeartbeatAck;

/// Answers every ping.
struct Answers;

impl Ping for Answers {
    fn ping(&self, _lease: &NodeLease) -> Option<HeartbeatAck> {
        Some(HeartbeatAck {
            same_process: true,
            held: 0,
            cap: 0,
            in_use: 0,
            refused: 0,
            draining: false,
        })
    }
}

/// A clock the test moves, shared by every node of a fleet.
struct Clock(AtomicI64);

impl LeaseClock for Clock {
    fn now_millis(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn pause(&self, pause: std::time::Duration) {
        let millis = i64::try_from(pause.as_millis()).unwrap_or(i64::MAX);
        self.0.fetch_add(millis, Ordering::SeqCst);
    }
}

/// Requests of every kind the emulator meters.
fn requests(emulator: &Emulator) -> u64 {
    [
        S3Op::Get,
        S3Op::GetRange,
        S3Op::Head,
        S3Op::Put,
        S3Op::Copy,
        S3Op::List,
        S3Op::Delete,
    ]
    .iter()
    .map(|op| emulator.requests_under(*op, ""))
    .sum()
}

/// `n` nodes' leases renewed now; the first node's membership, its view
/// refreshed, and the clock every node reads.
fn fleet(emulator: &Arc<Emulator>, n: usize) -> (Arc<Membership>, Arc<Clock>) {
    let clock = Arc::new(Clock(AtomicI64::new(1_700_000_000_000)));
    let store: Arc<dyn BlobStore> = Arc::clone(emulator) as Arc<dyn BlobStore>;
    let mut first = None;
    for i in 0..n {
        let membership = Arc::new(
            Membership::new(
                Arc::clone(&store),
                "d/",
                Arc::clone(&clock) as Arc<dyn LeaseClock>,
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 16,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        );
        let mut lease = NodeLease::new(
            &format!("n{i}"),
            "e",
            &format!("127.0.0.1:{}", 9300_usize.saturating_add(i)),
            0,
        );
        lease.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
        membership.renew(&lease).expect("renew");
        first = first.or(Some(membership));
    }
    let membership = first.expect("a node");
    membership.refresh().expect("refresh");
    (membership, clock)
}

#[test]
fn a_round_of_pings_makes_no_s3_request() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let (membership, _clock) = fleet(&emulator, 8);
    let pinger = Pinger::new(Answers, membership, "n0", 16);
    let before = requests(&emulator);
    assert!(pinger.round(Mode::Verdict).is_empty());
    oss_testkit::budget::check(
        "lease.heartbeat.ping.requests",
        requests(&emulator).saturating_sub(before),
        "S3 requests in one round of pings",
    );
}

/// Every node answers but `n3`, which every probe finds silent.
struct SilentN3;

impl Ping for SilentN3 {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        (lease.node_id != "n3")
            .then(|| Answers.ping(lease))
            .flatten()
    }
    fn probe(&self, _via: &NodeLease, target: &NodeLease) -> Probe {
        if target.node_id == "n3" {
            Probe::Silent
        } else {
            Probe::Answered
        }
    }
}

/// docs/specs/zone-loss-takeover/SPEC.md: peers agree a node is dead, but
/// the lease this node holds is within its due time, so the judgement reads
/// nothing from the store; once the held copy is past due, the judgement
/// does read it.
#[test]
fn judging_a_silent_node_whose_held_lease_is_fresh_makes_no_s3_request() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let (membership, clock) = fleet(&emulator, 12);
    let live = membership.current();
    let suspect = live.iter().find(|l| l.node_id == "n3").expect("n3");
    let me = watchers(suspect, &live).remove(0);
    let judge = Judge::new(Arc::clone(&membership));
    let before = requests(&emulator);
    for _ in 0..3 {
        assert!(
            judge
                .act(&SilentN3, &me, &["n3".to_owned()], true, false)
                .is_empty()
        );
    }
    oss_testkit::budget::check(
        "lease.heartbeat.renewing_suspect.requests",
        requests(&emulator).saturating_sub(before),
        "S3 requests in three judgements of a silent node whose held lease is fresh",
    );
    clock.pause(std::time::Duration::from_secs(45));
    let before = requests(&emulator);
    let _verdicts = judge.act(&SilentN3, &me, &["n3".to_owned()], true, false);
    assert!(
        requests(&emulator) > before,
        "a held lease past due is checked against the store"
    );
}
