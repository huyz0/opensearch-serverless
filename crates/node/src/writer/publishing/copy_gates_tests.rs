//! docs/specs/ebs-copy-confirm AC-36: a node made to publish after copies
//! publishes nothing before its gates are installed, and judges whether a
//! shard may be taken from its fleet without making a publisher.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::copies::CopyRule;
use oss_cluster::placement::ROLE_SEARCH;
use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse};
use oss_writer::publish::lazy::Policy;

use super::Publishing;
use crate::copy_gate::{ConfirmLink, CopyGates, GateConfig, LinkError, Mode};
use crate::push_link::Leases;

const NOW: i64 = 1_000_000;

struct Fleet(Mutex<Arc<[NodeLease]>>);

impl Leases for Fleet {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0.lock().expect("fleet"))
    }
}

struct Never;

impl ConfirmLink for Never {
    fn confirm(
        &self,
        _: &NodeLease,
        _: &CopyConfirmRequest,
        _: Instant,
    ) -> Result<CopyConfirmResponse, LinkError> {
        panic!("nobody is asked in these tests")
    }
}

fn lease(node: &str, zone: &str) -> NodeLease {
    let mut lease = NodeLease::new(node, "e", "127.0.0.1:9300", NOW + 60_000);
    lease.set_zone(Some(zone.to_owned()));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

fn publishing() -> Publishing {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 3));
    Publishing::new(store, "", "w", Policy::new(0, 0, 250), Box::new(|| 1_000))
}

fn gates(fleet: &Arc<Fleet>) -> Arc<CopyGates> {
    CopyGates::with_clock(
        "w",
        "",
        Arc::clone(fleet) as Arc<dyn Leases>,
        Arc::new(Never),
        GateConfig {
            mode: Mode::Enforce,
            rule: CopyRule::new(2, 2).expect("rule"),
            deadline: Duration::from_secs(1),
        },
        Box::new(|| NOW),
    )
}

// docs/specs/ebs-copy-confirm AC-36
#[test]
fn ac36_nothing_publishes_before_the_gates_and_readiness_follows_the_fleet() {
    let key = ("u1".to_owned(), 0);
    let fleet = Arc::new(Fleet(Mutex::new(vec![lease("w", "a")].into())));

    let plain = publishing();
    assert!(plain.copies_ready(&key, "logs"), "not gated");
    assert!(
        !plain.set_copy_gates(gates(&fleet)),
        "not made to expect them"
    );
    assert_eq!(plain.flush_threads(), 1);

    let gated = publishing().expecting_copy_gates();
    assert!(!gated.copies_ready(&key, "logs"), "no gates yet");
    assert!(
        gated
            .with_publisher(&key, "logs", |_, _, _| Ok(()))
            .is_err(),
        "no publish before the gates"
    );
    assert!(gated.flush_threads() >= 8);
    assert!(gated.set_copy_gates(gates(&fleet)));
    assert!(!gated.set_copy_gates(gates(&fleet)), "once");
    assert!(
        !gated.copies_ready(&key, "logs"),
        "one zone cannot hold two"
    );
    assert!(
        super::lock(&gated.publishers).is_empty(),
        "readiness makes no publisher"
    );
    *fleet.0.lock().expect("fleet") = vec![lease("w", "a"), lease("b1", "b")].into();
    assert!(gated.copies_ready(&key, "logs"), "a holder in another zone");
    gated
        .with_publisher(&key, "logs", |publisher, _, _| {
            assert!(publisher.has_copy_gate(), "a publisher gets its gate");
            Ok(())
        })
        .expect("publishes after the gates");
}
