//! docs/specs/metadata-on-state/SPEC.md AC-27: a membership keeps its
//! leases, members index, digest and verdict slots in the register store it
//! is given. On in-memory state the same joins, refreshes, revocations,
//! verdicts and releases give the same answers with no request to the
//! bucket; over the bucket's own registers, `with_state` makes exactly the
//! requests `new` always made, kind by kind.

use std::sync::Arc;

use oss_blob::state::{BlobState, MemState, MeteredState, StateCounts, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::{LeaseClock, Membership};

use crate::leases::{BASE, Fleet, TTL, ids, lease};

const KINDS: [S3Op; 7] = [
    S3Op::Get,
    S3Op::GetRange,
    S3Op::Head,
    S3Op::Put,
    S3Op::Copy,
    S3Op::List,
    S3Op::Delete,
];

/// Node `id`'s membership over the fleet's bucket, its registers in `state`
/// when given.
fn node(fleet: &Fleet, state: Option<&Arc<dyn StateStore>>) -> Membership {
    let mut made = fleet.node();
    if let Some(state) = state {
        made = made.with_state(Arc::clone(state));
    }
    made
}

/// Two nodes join, see each other, one is judged dead and revoked, its
/// renewal is refused, and the other leaves: every answer written down.
fn script(fleet: &Fleet, state: Option<&Arc<dyn StateStore>>) -> Vec<String> {
    let (n1, n2) = (node(fleet, state), node(fleet, state));
    let mut seen = Vec::new();
    seen.push(format!("n1 joins {}", n1.renew(&lease("n1")).is_ok()));
    seen.push(format!("n2 joins {}", n2.renew(&lease("n2")).is_ok()));
    seen.push(format!("enrolled {:?}", n1.enrolled_ids().unwrap()));
    seen.push(format!("live {:?}", ids(&n1.refresh().unwrap().live)));
    seen.push(format!(
        "reads n2 {:?}",
        n1.read("n2").unwrap().map(|l| l.ephemeral_id)
    ));
    seen.push(format!(
        "slot {}",
        n1.take_verdict_slot("n2#en2", 2).unwrap()
    ));
    seen.push(format!(
        "slot again {}",
        n1.take_verdict_slot("n2#en2", 2).unwrap()
    ));
    seen.push(format!("dead {:?}", n1.revoke_dead("n2", "en2")));
    seen.push(format!("n2 renews {}", n2.renew(&lease("n2")).is_ok()));
    fleet.clock.advance(TTL + 1);
    seen.push(format!("n1 renews {}", n1.renew(&lease("n1")).is_ok()));
    seen.push(format!("live after {:?}", ids(&n1.refresh().unwrap().live)));
    seen.push(format!("revoke n2 {}", n1.revoke("n2", Some("en2"))));
    n1.release("n1").unwrap();
    seen.push(format!(
        "enrolled at the end {:?}",
        n2.enrolled_ids().unwrap()
    ));
    seen
}

fn kinds(meter: &oss_blob::Meter) -> Vec<(S3Op, u64)> {
    KINDS.iter().map(|&op| (op, meter.count(op))).collect()
}

#[test]
fn a_membership_on_a_register_store_answers_as_on_the_bucket_with_nothing_in_it() {
    let bucket = Fleet::new();
    let on_bucket = script(&bucket, None);
    let bucket_requests = bucket.total();

    let fleet = Fleet::new();
    let counts = Arc::new(StateCounts::new("memory"));
    let mem = Arc::new(MemState::new(1 << 20));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(mem.clone(), Arc::clone(&counts)));
    let on_state = script(&fleet, Some(&state));

    assert_eq!(on_state, on_bucket);
    assert_eq!(on_state[2], r#"enrolled ["n1", "n2"]"#);
    assert_eq!(on_state[8], "n2 renews false", "{on_state:?}");
    assert_eq!(fleet.total(), 0, "no lease request reaches the bucket");
    let mut buf = vec![0u8; 1 << 16];
    assert!(
        mem.read(&format!("{BASE}cluster/members/lease-n2"), &mut buf)
            .unwrap()
            .is_some(),
        "the revoked lease is in the register store"
    );
    // Each register request the bucket took is one state operation.
    assert!(counts.total() > 15, "{}", counts.total());
    assert_eq!(counts.total(), bucket_requests);
}

#[test]
fn over_the_bucket_registers_with_state_makes_the_requests_new_made() {
    let direct = Fleet::new();
    let answers = script(&direct, None);

    let unused = Fleet::new();
    let adapted = Arc::new(Emulator::new(64 << 20, 1));
    let inner: Arc<dyn BlobStore> = adapted.clone();
    let state: Arc<dyn StateStore> = Arc::new(BlobState::new(inner));
    assert_eq!(script(&unused, Some(&state)), answers);

    assert_eq!(kinds(adapted.meter()), kinds(direct.store.meter()));
    assert_eq!(adapted.meter().total(), direct.total());
    assert_eq!(unused.total(), 0);
}

#[test]
fn a_membership_is_built_over_the_bucket_until_moved() {
    let fleet = Fleet::new();
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let made = Membership::new(store, BASE, clock, fleet.config(false)).unwrap();
    assert!(
        made.state()
            .read(&format!("{BASE}cluster/members/lease-n1"), &mut [0u8; 64])
            .unwrap()
            .is_none()
    );
    let moved: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let made = made.with_state(Arc::clone(&moved));
    assert!(Arc::ptr_eq(made.state(), &moved));
}
