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
    Publishing::new(
        crate::meta_registers::MetaRegisters::default(),
        store,
        "",
        "w",
        Policy::new(0, 0, 250),
        Box::new(|| 1_000),
    )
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
            rate: 0,
            spare: 0,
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

fn gates_at(fleet: &Arc<Fleet>, mode: Mode) -> Arc<CopyGates> {
    let gates = gates(fleet);
    let mut config = gates.config();
    config.mode = mode;
    gates.set_config(config);
    gates
}

fn is_wide(gate: &crate::writer::gate::Gate<'_>) -> bool {
    matches!(gate, crate::writer::gate::Gate::Wide { .. })
}

// docs/specs/ebs-opt-in AC-5 and AC-6: a node not made to publish after
// copies takes gates; a shard whose mode is off publishes as it always did
// (one pass and flush thread, the node-wide lock, nothing asked), and one
// whose index enforces is gated at its next publish, without a restart.
#[test]
fn offered_gates_change_nothing_while_off_and_gate_a_shard_its_index_turns_on() {
    let key = ("u1".to_owned(), 0);
    let fleet = Arc::new(Fleet(Mutex::new(vec![lease("w", "a")].into())));
    let plain = publishing();
    let gates = gates_at(&fleet, Mode::Off);
    let own = Arc::new(Mutex::new(None));
    let read = Arc::clone(&own);
    gates.set_index_modes(Box::new(move |_, _| Some(*read.lock().expect("mode"))));
    assert!(plain.offer_copy_gates(Arc::clone(&gates)), "taken");
    assert!(!plain.offer_copy_gates(Arc::clone(&gates)), "once");
    assert!(
        !publishing()
            .expecting_copy_gates()
            .offer_copy_gates(Arc::clone(&gates))
    );

    assert!(
        is_wide(&plain.gate(&key, "logs")),
        "off: the node-wide lock"
    );
    assert_eq!((plain.pass_threads(), plain.flush_threads()), (1, 1));
    assert!(plain.copies_ready(&key, "logs"), "off holds nothing back");
    plain
        .with_publisher(&key, "logs", |publisher, _, _| {
            assert!(publisher.gate_ready(), "ready, asking nobody");
            Ok(())
        })
        .expect("publishes");

    *own.lock().expect("mode") = Some(Mode::Enforce);
    assert!(!is_wide(&plain.gate(&key, "logs")), "its own lock once on");
    assert!(plain.pass_threads() >= 8 && plain.flush_threads() >= 8);
    assert!(
        !plain.copies_ready(&key, "logs"),
        "one zone cannot hold two"
    );

    *own.lock().expect("mode") = Some(Mode::Off);
    assert!(
        plain.copies_ready(&key, "logs"),
        "off: the refusal is cleared"
    );
    assert!(is_wide(&plain.gate(&key, "logs")), "off again");
    assert_eq!((plain.pass_threads(), plain.flush_threads()), (1, 1));

    // The cluster's mode on gates every shard that does not set its own.
    *own.lock().expect("mode") = None;
    let mut config = gates.config();
    config.mode = Mode::Observe;
    gates.set_config(config);
    assert!(!is_wide(&plain.gate(&key, "logs")));
    assert!(plain.pass_threads() >= 8);
}

// docs/specs/ebs-opt-in AC-6: with packs on, a shard whose index enforces is
// still noted, so threads rise and node stats show the gates; a cache miss
// keeps what was last found rather than put the shard under the node-wide
// lock while its gate still waits on holders; a shard refused at open shows
// the gates too.
#[test]
fn a_gating_shard_is_noted_with_packs_on_through_a_miss_and_when_refused() {
    let key = ("u1".to_owned(), 0);
    let fleet = Arc::new(Fleet(Mutex::new(vec![lease("w", "a")].into())));
    let packed = publishing().with_packs(super::PackConfig {
        publish_threads: 2,
        ..super::PackConfig::default()
    });
    let gates = gates_at(&fleet, Mode::Off);
    // `None` a miss, `Some(None)` cached with no mode of its own.
    let own = Arc::new(Mutex::new(Some(Some(Mode::Enforce))));
    let read = Arc::clone(&own);
    gates.set_index_modes(Box::new(move |_, _| *read.lock().expect("mode")));
    assert!(packed.offer_copy_gates(Arc::clone(&gates)));
    assert_eq!(packed.pass_threads(), 2, "nothing found on yet");
    drop(packed.gate(&key, "logs"));
    assert!(
        packed.pass_threads() >= 8,
        "noted though packs take their own lock"
    );
    assert!(packed.some_gated());

    let plain = publishing();
    assert!(plain.offer_copy_gates(Arc::clone(&gates)));
    assert!(
        !is_wide(&plain.gate(&key, "logs")),
        "enforcing: its own lock"
    );
    *own.lock().expect("mode") = None;
    assert!(!is_wide(&plain.gate(&key, "logs")), "a miss keeps it on");
    assert!(plain.pass_threads() >= 8);
    *own.lock().expect("mode") = Some(None);
    assert!(
        is_wide(&plain.gate(&key, "logs")),
        "cached unset: the cluster's off"
    );

    let refused = publishing();
    *own.lock().expect("mode") = Some(Some(Mode::Enforce));
    let fresh = gates_at(&fleet, Mode::Off);
    let read = Arc::clone(&own);
    fresh.set_index_modes(Box::new(move |_, _| *read.lock().expect("mode")));
    assert!(refused.offer_copy_gates(fresh));
    assert!(!refused.some_gated(), "nothing yet");
    assert!(
        !refused.copies_ready(&key, "logs"),
        "one zone cannot hold two"
    );
    assert!(refused.some_gated(), "a shard refused at open is shown");
}
