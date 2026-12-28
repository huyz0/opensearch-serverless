//! The guarded call (docs/specs/plugin-system AC-7, AC-10, AC-11).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_ext::breaker::{BreakerConfig, BreakerState};
use oss_ext::native::{Guard, GuardError, NativeInstance};
use oss_ext::{CallError, FailureKind, Status};

fn guard() -> Guard {
    Guard::new(
        BreakerConfig {
            jitter_permille: 0,
            ..BreakerConfig::default()
        },
        1,
    )
}

fn now() -> u64 {
    0
}

/// Answers by the first input byte: 0 echoes, 1 panics, 2 fails as a module,
/// 3 rejects the input, 4 answers 10 bytes whatever the ceiling.
struct Scripted {
    calls: AtomicUsize,
}

impl NativeInstance for Scripted {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn call(&self, _point: &str, input: &[u8], _max_out: usize) -> Result<Vec<u8>, CallError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match input.first().copied().unwrap_or(0) {
            1 => panic!("boom"),
            2 => Err(CallError::from_status(Status::Module, b"bad")),
            3 => Err(CallError::from_status(Status::InvalidArgument, b"no")),
            4 => Ok(vec![0; 10]),
            _ => Ok(input.to_vec()),
        }
    }
}

fn scripted() -> Scripted {
    Scripted {
        calls: AtomicUsize::new(0),
    }
}

#[test]
fn a_call_answers_and_the_next_is_served_after_a_panic() {
    let (g, p) = (guard(), scripted());
    assert_eq!(g.call(&p, "t", "rest", &[0, 7], 16, now), Ok(vec![0, 7]));
    let e = g.call(&p, "t", "rest", &[1], 16, now).expect_err("panics");
    assert_eq!(e, GuardError::Panicked);
    assert_eq!((e.http_status(), e.code()), (500, "plugin_failed"));
    assert_eq!(g.call(&p, "t", "rest", &[0, 8], 16, now), Ok(vec![0, 8]));
}

#[test]
fn an_output_over_the_ceiling_is_malformed_not_returned() {
    let (g, p) = (guard(), scripted());
    assert_eq!(g.call(&p, "t", "rest", &[4], 10, now), Ok(vec![0; 10]));
    let e = g.call(&p, "t", "rest", &[4], 9, now).expect_err("over");
    assert_eq!((e.http_status(), e.code()), (502, "plugin_malformed"));
}

// A module failure and a panic are failures a caller's input can cause: they open the tenant's breaker.
#[test]
fn five_failures_open_the_breaker_and_an_open_breaker_calls_nothing() {
    let (g, p) = (guard(), scripted());
    for _ in 0..4 {
        let _ = g.call(&p, "t", "rest", &[2], 16, now);
    }
    assert_eq!(g.tenant_state("t"), BreakerState::Closed);
    let _ = g.call(&p, "t", "rest", &[1], 16, now);
    assert_eq!(g.tenant_state("t"), BreakerState::Open);
    assert_eq!(g.state(), BreakerState::Closed, "the plugin's own breaker");
    let before = p.calls.load(Ordering::SeqCst);
    let e = g.call(&p, "t", "rest", &[0], 16, now).expect_err("open");
    assert_eq!((e.http_status(), e.code()), (503, "plugin_unavailable"));
    assert_eq!(p.calls.load(Ordering::SeqCst), before, "no call was made");
}

#[test]
fn a_rejected_input_never_counts_against_the_plugin() {
    let (g, p) = (guard(), scripted());
    for _ in 0..30 {
        let e = g.call(&p, "t", "rest", &[3], 16, now).expect_err("rejects");
        assert_eq!((e.http_status(), e.code()), (400, "plugin_rejected"));
    }
    assert_eq!(g.state(), BreakerState::Closed);
}

#[test]
fn a_failed_call_is_a_plugin_failure_with_its_detail() {
    let (g, p) = (guard(), scripted());
    match g.call(&p, "t", "rest", &[2], 16, now) {
        Err(GuardError::Failed(e)) => {
            assert_eq!(e.kind(), FailureKind::ModuleFailed);
            assert_eq!(e.detail(), "bad");
        }
        other => panic!("{other:?}"),
    }
}

/// Holds every call until released, telling the test each one arrived.
struct Blocking {
    arrived: Mutex<SyncSender<()>>,
    release: Mutex<Receiver<()>>,
}

impl NativeInstance for Blocking {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn call(&self, _p: &str, _i: &[u8], _m: usize) -> Result<Vec<u8>, CallError> {
        self.arrived.lock().expect("lock").send(()).expect("send");
        let _ = self
            .release
            .lock()
            .expect("lock")
            .recv_timeout(Duration::from_secs(5));
        Ok(Vec::new())
    }
}

#[test]
fn the_bulkhead_holds_eight_a_plugin_and_two_a_tenant_and_queues_nothing() {
    let (arrived_tx, arrived_rx) = sync_channel(16);
    let (release_tx, release_rx) = sync_channel(16);
    let plugin = Arc::new(Blocking {
        arrived: Mutex::new(arrived_tx),
        release: Mutex::new(release_rx),
    });
    let g = Arc::new(guard());
    let mut handles = Vec::new();
    // Four tenants, two calls each: eight running.
    for tenant in ["a", "a", "b", "b", "c", "c", "d", "d"] {
        let (g, p) = (g.clone(), plugin.clone());
        handles.push(std::thread::spawn(move || {
            g.call(&*p, tenant, "rest", &[], 16, now)
        }));
    }
    for _ in 0..8 {
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("each of the eight arrives");
    }
    // The ninth, for a fresh tenant, and a third for tenant "a".
    let e = g
        .call(&*plugin, "e", "rest", &[], 16, now)
        .expect_err("full");
    assert_eq!((e,), (GuardError::PluginBusy,));
    let e = g
        .call(&*plugin, "a", "rest", &[], 16, now)
        .expect_err("full");
    assert!(matches!(e, GuardError::PluginBusy | GuardError::TenantBusy));
    for _ in 0..8 {
        release_tx.send(()).expect("release");
    }
    for h in handles {
        assert!(h.join().expect("joined").is_ok());
    }
    // Every place is free again, so a tenant gets its two.
    drop(release_tx);
    let tenant_only = guard();
    let (a2, r2) = sync_channel(16);
    let (rel2, rr2) = sync_channel(16);
    let p2 = Arc::new(Blocking {
        arrived: Mutex::new(a2),
        release: Mutex::new(rr2),
    });
    let g2 = Arc::new(tenant_only);
    let mut hs = Vec::new();
    for _ in 0..2 {
        let (g, p) = (g2.clone(), p2.clone());
        hs.push(std::thread::spawn(move || {
            g.call(&*p, "x", "rest", &[], 16, now)
        }));
    }
    for _ in 0..2 {
        r2.recv_timeout(Duration::from_secs(5)).expect("arrives");
    }
    let e = g2.call(&*p2, "x", "rest", &[], 16, now).expect_err("third");
    assert_eq!(e, GuardError::TenantBusy);
    assert_eq!(e.http_status(), 429);
    // Another tenant is not held up by x.
    for _ in 0..2 {
        rel2.send(()).expect("release");
    }
    for h in hs {
        assert!(h.join().expect("joined").is_ok());
    }
}

/// Asks the guard for its state from inside the call: a lock held across the
/// call would deadlock this.
struct Reentrant {
    guard: Arc<Guard>,
}

impl NativeInstance for Reentrant {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn call(&self, _p: &str, _i: &[u8], _m: usize) -> Result<Vec<u8>, CallError> {
        assert_eq!(self.guard.state(), BreakerState::Closed);
        panic!("after using the guard");
    }
}

#[test]
fn no_lock_is_held_across_a_call_and_a_panic_frees_its_place() {
    let g = Arc::new(guard());
    let p = Reentrant { guard: g.clone() };
    assert_eq!(
        g.call(&p, "t", "rest", &[], 16, now),
        Err(GuardError::Panicked)
    );
    // Panics eight times over would fill the bulkhead if places leaked.
    for _ in 0..4 {
        assert_eq!(
            g.call(&p, "t", "rest", &[], 16, now),
            Err(GuardError::Panicked)
        );
    }
}

#[test]
fn each_failure_has_its_status_and_error_type() {
    let status = |e: GuardError| (e.http_status(), e.code());
    assert_eq!(
        status(GuardError::Failed(CallError::busy())),
        (429, "plugin_busy")
    );
    assert_eq!(
        status(GuardError::Failed(CallError::from_status(
            Status::Module,
            b""
        ))),
        (400, "plugin_failed")
    );
    assert_eq!(
        status(GuardError::Failed(CallError::trap("t"))),
        (400, "plugin_failed")
    );
    assert_eq!(
        status(GuardError::Failed(CallError::malformed(9))),
        (502, "plugin_malformed")
    );
    assert_eq!(
        status(GuardError::Failed(CallError::from_status(
            Status::Limit,
            b""
        ))),
        (400, "plugin_failed")
    );
    assert_eq!(status(GuardError::PluginBusy), (429, "plugin_busy"));
    assert_eq!(status(GuardError::TenantBusy), (429, "plugin_busy"));
    assert_eq!(status(GuardError::BreakerOpen), (503, "plugin_unavailable"));
    assert_eq!(status(GuardError::Panicked), (500, "plugin_failed"));
}

#[test]
fn a_tenant_with_nothing_running_holds_no_entry() {
    let (g, p) = (guard(), scripted());
    assert_eq!(g.tenants_in_flight(), 0);
    let _ = g.call(&p, "a", "rest", &[0], 16, now);
    let _ = g.call(&p, "b", "rest", &[1], 16, now);
    assert_eq!(
        g.tenants_in_flight(),
        0,
        "freed after a call and after a panic"
    );
}

#[test]
fn a_call_with_no_tenant_is_held_to_the_plugins_limit_only() {
    let (arrived_tx, arrived_rx) = sync_channel(16);
    let (release_tx, release_rx) = sync_channel(16);
    let plugin = Arc::new(Blocking {
        arrived: Mutex::new(arrived_tx),
        release: Mutex::new(release_rx),
    });
    let g = Arc::new(guard());
    let mut handles = Vec::new();
    for _ in 0..4 {
        let (g, p) = (g.clone(), plugin.clone());
        handles.push(std::thread::spawn(move || {
            g.call(&*p, "", "rest", &[], 16, now)
        }));
    }
    for _ in 0..4 {
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("four calls with no tenant run at once");
    }
    assert_eq!(g.tenants_in_flight(), 0);
    for _ in 0..4 {
        release_tx.send(()).expect("release");
    }
    for h in handles {
        assert!(h.join().expect("joined").is_ok());
    }
}

// docs/specs/plugin-system AC-9: a call that ran out of time, and one that could not reach its plugin, are not the caller's input.
#[test]
fn a_timeout_is_a_504_and_an_unreachable_plugin_a_503_and_each_trips_the_breaker() {
    use oss_ext::native::GuardError;
    use oss_ext::{CallError, FailureKind};
    let t = CallError::timeout();
    assert_eq!(t.kind(), FailureKind::Timeout);
    assert_eq!(t.http_status(), 504);
    let u = CallError::unavailable("connection refused");
    assert_eq!(u.kind(), FailureKind::Unavailable);
    assert_eq!(u.http_status(), 503);
    assert_eq!(u.detail(), "connection refused");
    assert_eq!(GuardError::Failed(t).code(), "plugin_timeout");
    assert_eq!(GuardError::Failed(u).code(), "plugin_unavailable");
}

/// Every call runs out of a sandbox limit, as a spinning module does.
struct OverLimit;

impl NativeInstance for OverLimit {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn call(&self, _p: &str, _i: &[u8], _m: usize) -> Result<Vec<u8>, CallError> {
        Err(CallError::from_status(Status::Limit, b"fuel exhausted"))
    }
}

// ADR 0080 failure table: a fuel, memory, deadline or stack limit is
// `plugin_failed` and counts toward the breaker, so a module that spins on
// every call stops costing its fuel once the breaker opens.
#[test]
fn a_limit_is_plugin_failed_and_five_in_a_row_open_the_breaker() {
    let g = guard();
    for _ in 0..5 {
        let e = g.call(&OverLimit, "t", "rest", b"", 16, now).unwrap_err();
        assert_eq!((e.http_status(), e.code()), (400, "plugin_failed"));
    }
    assert_eq!(g.tenant_state("t"), BreakerState::Open);
    assert_eq!(
        g.call(&OverLimit, "t", "rest", b"", 16, now).unwrap_err(),
        GuardError::BreakerOpen
    );
}

/// Every call fails as the plugin's own fault would: it cannot be reached.
struct Away;

impl NativeInstance for Away {
    fn manifest(&self) -> Vec<u8> {
        Vec::new()
    }

    fn call(&self, _p: &str, _i: &[u8], _m: usize) -> Result<Vec<u8>, CallError> {
        Err(CallError::unavailable("connection refused"))
    }
}

// docs/specs/plugin-system AC-25: one tenant's calls that trap open that
// tenant's breaker only, and another tenant is served; a plugin that cannot
// be reached opens the plugin's breaker, for every tenant.
#[test]
fn a_tenant_cannot_open_the_breaker_for_others_and_an_unreachable_plugin_opens_it_for_all() {
    let (g, p) = (guard(), scripted());
    for _ in 0..5 {
        let _ = g.call(&p, "a", "rest", &[2], 16, now);
    }
    assert_eq!(g.tenant_state("a"), BreakerState::Open);
    assert_eq!(
        g.call(&p, "a", "rest", &[0], 16, now),
        Err(GuardError::BreakerOpen)
    );
    assert_eq!(g.tenant_state("b"), BreakerState::Closed);
    assert_eq!(g.call(&p, "b", "rest", &[0, 1], 16, now), Ok(vec![0, 1]));
    assert_eq!(g.state(), BreakerState::Closed);
    // With no tenant, a caller's input failure counts against the plugin.
    let g = guard();
    for _ in 0..5 {
        let _ = g.call(&p, "", "rest", &[2], 16, now);
    }
    assert_eq!(g.state(), BreakerState::Open);
    // The plugin's own failure opens its breaker for every tenant.
    let g = guard();
    for _ in 0..5 {
        let _ = g.call(&Away, "a", "rest", b"", 16, now);
    }
    assert_eq!(g.state(), BreakerState::Open);
    assert_eq!(g.tenant_state("a"), BreakerState::Closed);
    assert_eq!(
        g.call(&p, "b", "rest", &[0], 16, now),
        Err(GuardError::BreakerOpen)
    );
}

// The table of tenant breakers is bounded: past MAX_TENANTS the least recently used is dropped.
#[test]
fn the_tenant_breakers_are_bounded_and_drop_the_least_recently_used() {
    use oss_ext::native::MAX_TENANTS;
    assert_eq!(MAX_TENANTS, 1024);
    let (g, p) = (guard(), scripted());
    for _ in 0..5 {
        let _ = g.call(&p, "first", "rest", &[2], 16, now);
    }
    assert_eq!(g.tenant_state("first"), BreakerState::Open);
    for i in 0..MAX_TENANTS {
        let _ = g.call(&p, &format!("t{i}"), "rest", &[0], 16, now);
    }
    assert_eq!(g.tenant_breakers(), MAX_TENANTS);
    assert_eq!(
        g.tenant_state("first"),
        BreakerState::Closed,
        "dropped, so closed again"
    );
    // A tenant used recently is kept when another arrives.
    let _ = g.call(&p, "t0", "rest", &[0], 16, now);
    let _ = g.call(&p, "newcomer", "rest", &[0], 16, now);
    assert_eq!(g.tenant_breakers(), MAX_TENANTS);
    for _ in 0..5 {
        let _ = g.call(&p, "t0", "rest", &[2], 16, now);
    }
    assert_eq!(g.tenant_state("t0"), BreakerState::Open, "t0 was kept");
}

// A tenant whose breaker is half-open, refused by the plugin's open breaker, keeps no probe in flight.
#[test]
fn a_tenant_probe_refused_by_the_plugins_breaker_is_released() {
    use std::sync::atomic::AtomicU64;
    let g = guard();
    let p = scripted();
    let open_ms = BreakerConfig::default().open_ms;
    let clock = AtomicU64::new(0);
    let at = || clock.load(Ordering::SeqCst);
    for _ in 0..5 {
        let _ = g.call(&p, "a", "rest", &[2], 16, at);
    }
    assert_eq!(g.tenant_state("a"), BreakerState::Open);
    // The plugin's breaker opens just before the tenant's opening ends.
    clock.store(open_ms - 1, Ordering::SeqCst);
    for _ in 0..5 {
        let _ = g.call(&Away, "b", "rest", b"", 16, at);
    }
    assert_eq!(g.state(), BreakerState::Open);
    // The tenant's probe is admitted, then refused by the plugin's breaker: twice, so it was released.
    clock.store(open_ms, Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            g.call(&p, "a", "rest", &[0], 16, at),
            Err(GuardError::BreakerOpen)
        );
        assert_eq!(g.tenant_state("a"), BreakerState::HalfOpen);
    }
    // Once the plugin's opening ends, the tenant's next probe is made and closes both.
    clock.store(2 * open_ms, Ordering::SeqCst);
    assert_eq!(g.call(&p, "a", "rest", &[0, 2], 16, at), Ok(vec![0, 2]));
    assert_eq!(g.state(), BreakerState::Closed);
    assert_eq!(g.tenant_state("a"), BreakerState::Closed);
}

// Only a loaded library is metered; any other plugin answers no metering.
#[test]
fn a_plugin_that_is_not_a_library_has_no_metering() {
    assert_eq!(scripted().metering(), None);
}
