//! docs/specs/host-loss-writes AC-3, AC-5: a forward gives up on an owner this
//! node's lease view says is gone. One waiting for its answer ends as a
//! timeout once the owner's lease is revoked, replaced or run out, and a
//! bulk is not sent at all to an owner whose lease ran out; a live owner,
//! however slow, is waited for, and with the switch off nothing changes.

use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, Emulator};
use oss_cluster::{EarlyRevoke, LeaseClock, LeaseConfig, Membership};
use oss_format::NodeLease;
use oss_node::forward::{BulkForwarder, ForwardError};
use oss_node::push_link::Leases;
use oss_transport::auth::identity;
use oss_transport::client::{CallError, Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use super::forward::{Manual, Probe, T0, TTL, auth, budget, request, serve};

/// The forward's own timeout: long next to a give-up check.
const TIMEOUT: Duration = Duration::from_secs(3);

/// Holds every bulk for longer than the forward waits, counting them.
struct Stalled(Arc<AtomicU32>);

impl Handler for Stalled {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        self.0.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(5));
        Ok(())
    }
}

/// The leases the forwarder holds, which a test replaces mid-call.
#[derive(Clone)]
struct View(Arc<Mutex<Arc<[NodeLease]>>>);

impl Leases for View {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0.lock().expect("lock"))
    }
}

/// The owner's lease: 30 s, stamped, running out at `T0 + TTL`.
fn lease(address: &str, ephemeral: &str) -> NodeLease {
    let mut l = NodeLease::new("owner", ephemeral, address, T0 + TTL);
    l.lifetime_millis = Some(TTL);
    l
}

struct Rig {
    forwarder: BulkForwarder<View>,
    view: View,
    clock: Arc<Manual>,
    store: Arc<Emulator>,
    taken: Arc<AtomicU32>,
    address: String,
    _server: oss_transport::server::Server,
}

fn rig(give_up: Option<bool>) -> Rig {
    let taken = Arc::new(AtomicU32::new(0));
    let server = serve(Stalled(Arc::clone(&taken)));
    let address = server.address().to_string();
    let store = Arc::new(Emulator::new(64 << 20, 1));
    let clock = Arc::new(Manual(AtomicI64::new(T0)));
    let dynclock: Arc<dyn LeaseClock> = clock.clone();
    let dynstore: Arc<dyn BlobStore> = store.clone();
    let config = LeaseConfig {
        ttl_millis: TTL,
        max_members: 16,
        conditional_deletes: false,
    };
    let detector = Membership::new(dynstore, "", Arc::clone(&dynclock), config).expect("members");
    let early = Arc::new(EarlyRevoke::new(
        Arc::new(detector),
        Arc::new(Probe::default()),
        false,
    ));
    let view = View(Arc::new(Mutex::new(vec![lease(&address, "eph")].into())));
    let forwarder = BulkForwarder::new(
        Arc::new(Client::new(ClientConfig::default(), budget())),
        auth(&identity("coordinator", "ce")),
        view.clone(),
        early,
        dynclock,
    )
    .with_timeout(TIMEOUT);
    let forwarder = match give_up {
        Some(on) => forwarder.with_give_up(on),
        None => forwarder,
    };
    Rig {
        forwarder,
        view,
        clock,
        store,
        taken,
        address,
        _server: server,
    }
}

/// Forwards one bulk while `change` runs on the rig 300 ms in; gives the
/// error and how long the forward took.
fn forward_while(rig: &Rig, change: impl FnOnce(&Rig) + Send) -> (ForwardError, Duration) {
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(300));
            change(rig);
        });
        let started = Instant::now();
        let error = rig.forwarder.bulk("owner", &request()).unwrap_err();
        (error, started.elapsed())
    })
}

fn revoke(rig: &Rig) {
    let mut l = lease(&rig.address, "eph");
    l.revoked = true;
    *rig.view.0.lock().expect("lock") = vec![l].into();
}

fn replace(rig: &Rig) {
    *rig.view.0.lock().expect("lock") = vec![lease(&rig.address, "eph2")].into();
}

/// Past the expiry and the 30 s lease's skew margin of 937 ms.
fn run_out(rig: &Rig) {
    rig.clock.0.store(T0 + TTL + 938, Ordering::SeqCst);
}

#[test]
fn a_waiting_forward_ends_as_a_timeout_once_the_owners_process_is_gone() {
    for change in [revoke, replace, run_out] {
        let rig = rig(Some(true));
        let before = rig.store.meter().total();
        let (error, took) = forward_while(&rig, change);
        assert!(
            matches!(error, ForwardError::Failed(CallError::Timeout)),
            "{error:?}"
        );
        assert!(took < Duration::from_secs(1), "gave up after {took:?}");
        assert_eq!(
            rig.taken.load(Ordering::SeqCst),
            1,
            "sent once, never again"
        );
        assert_eq!(rig.store.meter().total(), before, "no request");
    }
}

#[test]
fn a_live_owner_or_the_switch_off_waits_the_timeout_out() {
    let nothing = |_: &Rig| {};
    for (give_up, change) in [
        (Some(true), nothing as fn(&Rig)),
        (Some(false), revoke),
        (Some(false), run_out),
    ] {
        let rig = rig(give_up);
        let (error, took) = forward_while(&rig, change);
        assert!(
            matches!(error, ForwardError::Failed(CallError::Timeout)),
            "{error:?}"
        );
        assert!(took >= TIMEOUT, "ended after {took:?}");
    }
}

#[test]
fn a_bulk_is_not_sent_to_an_owner_whose_lease_ran_out() {
    let rig = rig(Some(true));
    run_out(&rig);
    let before = rig.store.meter().total();
    let error = rig.forwarder.bulk("owner", &request()).unwrap_err();
    assert!(matches!(error, ForwardError::Lapsed), "{error:?}");
    assert_eq!(rig.taken.load(Ordering::SeqCst), 0, "nothing sent");
    assert_eq!(rig.store.meter().total(), before, "no request");
    // Within the margin, and with the switch off, the owner is still asked.
    let within = self::rig(Some(true));
    within.clock.0.store(T0 + TTL + 937, Ordering::SeqCst);
    let off = self::rig(Some(false));
    run_out(&off);
    for rig in [within, off] {
        let error = rig.forwarder.bulk("owner", &request()).unwrap_err();
        assert!(
            matches!(error, ForwardError::Failed(CallError::Timeout)),
            "{error:?}"
        );
        assert_eq!(rig.taken.load(Ordering::SeqCst), 1);
    }
}
