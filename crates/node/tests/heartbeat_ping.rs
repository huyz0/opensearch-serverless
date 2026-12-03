//! docs/specs/lease-heartbeat, request budget: a round of a watcher's pings
//! makes no S3 request, because a ping goes node to node over the transport
//! and reads the view the node already holds.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::lease::heartbeat::{HEARTBEAT_ROLE, Mode};
use oss_cluster::lease::{LeaseConfig, Membership, SystemClock};
use oss_format::NodeLease;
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

fn requests(emulator: &Emulator) -> u64 {
    [S3Op::Get, S3Op::Put, S3Op::Head, S3Op::List, S3Op::Delete]
        .iter()
        .map(|op| emulator.requests_under(*op, ""))
        .sum()
}

#[test]
fn a_round_of_pings_makes_no_s3_request() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as Arc<dyn BlobStore>;
    let mut first = None;
    for i in 0..8 {
        let membership = Arc::new(
            Membership::new(
                Arc::clone(&store),
                "d/",
                Arc::new(SystemClock),
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 16,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        );
        let mut lease =
            NodeLease::new(&format!("n{i}"), "e", &format!("127.0.0.1:{}", 9300 + i), 0);
        lease.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
        membership.renew(&lease).expect("renew");
        first = first.or(Some(membership));
    }
    let membership = first.expect("a node");
    membership.refresh().expect("refresh");
    let pinger = Pinger::new(Answers, membership, "n0", 16);
    let before = requests(&emulator);
    assert!(pinger.round(Mode::Verdict).is_empty());
    oss_testkit::budget::check(
        "lease.heartbeat.ping.requests",
        requests(&emulator).saturating_sub(before),
        "S3 requests in one round of pings",
    );
}
