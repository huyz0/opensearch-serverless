//! Local revocation never falls back to policy known to predate a write.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::emulator::faults::Faults;
use oss_blob::{BlobStore, Emulator, S3Op};

use crate::security_authn::{ADMIN, API, INTERVAL, Rig, call, make_user, rig, rig_over};

const AUTHINFO: &str = "/_plugins/_security/authinfo";
const USER: &str = "u:Zz9!longEnough";

fn down(r: &Rig, yes: bool) {
    r.store.set_faults(
        S3Op::Get,
        Faults {
            fail_ppm: if yes { 1_000_000 } else { 0 },
            throttle_ppm: 0,
        },
    );
}

fn status(r: &Rig, credentials: &str) -> u16 {
    call(r, Some(credentials), "GET", AUTHINFO, None).0
}

// docs/specs/security-local-revocation AC-1
#[test]
fn local_credential_revocations_fail_closed_when_the_reload_fails() {
    for (method, suffix, body, replaced) in [
        ("DELETE", "/u", None, false),
        ("PUT", "/u", Some(r#"{"password":"New!passwordX"}"#), true),
        (
            "PATCH",
            "/u",
            Some(r#"[{"op":"add","path":"/password","value":"New!passwordX"}]"#),
            true,
        ),
        ("PATCH", "", Some(r#"[{"op":"remove","path":"/u"}]"#), false),
    ] {
        let r = rig();
        make_user(&r, "u", "Zz9!longEnough");
        assert_eq!(status(&r, USER), 200);
        assert_eq!(
            status(&r, USER),
            200,
            "prime the successful credential cache"
        );
        let reply = call(
            &r,
            Some(ADMIN),
            method,
            &format!("{API}/internalusers{suffix}"),
            body,
        );
        assert_eq!(reply.0, 200, "{method} {suffix}: {reply:?}");
        down(&r, true);
        assert_eq!(status(&r, USER), 503, "{method} {suffix}");
        assert_eq!(status(&r, ADMIN), 503, "no administrator bypass");
        down(&r, false);
        assert_eq!(status(&r, USER), 503, "backoff still holds after recovery");
        r.now.fetch_add(1_000, Ordering::SeqCst);
        assert_eq!(status(&r, USER), 401, "{method} {suffix}");
        if replaced {
            assert_eq!(status(&r, "u:New!passwordX"), 200);
        }
        assert_eq!(r.store.meter().count(S3Op::List), 0);
    }
}

// docs/specs/security-local-revocation AC-1
#[test]
fn a_revoked_admin_mapping_cannot_reuse_its_cached_privileges() {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    let mapped = call(
        &r,
        Some(ADMIN),
        "PUT",
        &format!("{API}/rolesmapping/all_access"),
        Some(r#"{"users":["u"]}"#),
    );
    assert_eq!(mapped.0, 201, "{mapped:?}");
    assert_eq!(
        call(&r, Some(USER), "GET", &format!("{API}/roles"), None).0,
        200
    );
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "DELETE",
            &format!("{API}/rolesmapping/all_access"),
            None
        )
        .0,
        200
    );
    down(&r, true);
    assert_eq!(
        call(&r, Some(USER), "GET", &format!("{API}/roles"), None).0,
        503
    );
    down(&r, false);
    r.now.fetch_add(1_000, Ordering::SeqCst);
    assert_eq!(
        call(&r, Some(USER), "GET", &format!("{API}/roles"), None).0,
        403
    );
    assert_eq!(
        status(&r, USER),
        200,
        "identity survives its grant's revocation"
    );
}

// docs/specs/security-local-revocation AC-3
#[test]
fn two_nodes_and_a_restart_preserve_the_outage_revocation_bound() {
    let store = Arc::new(Emulator::new(1 << 28, 5));
    let a = rig_over(Arc::clone(&store));
    let b = rig_over(Arc::clone(&store));
    make_user(&a, "u", "Zz9!longEnough");
    assert_eq!(status(&a, USER), 200);
    assert_eq!(status(&b, USER), 200);
    assert_eq!(
        call(
            &a,
            Some(ADMIN),
            "DELETE",
            &format!("{API}/internalusers/u"),
            None
        )
        .0,
        200
    );
    down(&a, true);
    assert_eq!(status(&a, USER), 503);
    b.now.fetch_add(INTERVAL, Ordering::SeqCst);
    assert_eq!(status(&b, USER), 200, "remote last-good grace is bounded");
    b.now.fetch_add(INTERVAL * 2 - 1, Ordering::SeqCst);
    assert_eq!(status(&b, USER), 200, "just inside the bound");
    b.now.fetch_add(1, Ordering::SeqCst);
    assert_eq!(status(&b, USER), 503, "exactly at the bound");
    drop(b);
    let restarted = rig_over(store);
    assert_eq!(
        status(&restarted, USER),
        503,
        "restart has no permissive default"
    );
    down(&a, false);
    a.now.fetch_add(1_000, Ordering::SeqCst);
    restarted.now.fetch_add(1_000, Ordering::SeqCst);
    assert_eq!(status(&a, USER), 401);
    assert_eq!(status(&restarted, USER), 401);
    assert_eq!(status(&a, ADMIN), 200);
    assert_eq!(status(&restarted, ADMIN), 200);
    assert_eq!(a.store.meter().count(S3Op::List), 0);
}

// docs/specs/security-local-revocation AC-2
#[test]
fn a_lost_delete_response_still_invalidates_the_local_snapshot() {
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    assert_eq!(status(&r, USER), 200);
    r.store.lose_response_next(S3Op::Put, 1);
    let reply = call(
        &r,
        Some(ADMIN),
        "DELETE",
        &format!("{API}/internalusers/u"),
        None,
    );
    assert_eq!(
        reply.0, 500,
        "the marker landed but its response was lost: {reply:?}"
    );
    let before = r.store.meter().total();
    assert_eq!(
        status(&r, USER),
        401,
        "never use a known-uncertain snapshot"
    );
    oss_testkit::budget::check(
        "security.revoke.uncertain_reload.requests",
        r.store.meter().total() - before,
        "committed delete, lost response",
    );
    assert_eq!(status(&r, ADMIN), 200);
}

// docs/specs/security-local-revocation AC-2
#[test]
fn a_partial_bulk_patch_invalidates_each_committed_revocation() {
    use oss_blob::emulator::hold::Release;
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    make_user(&r, "v", "Yy8!longEnough");
    assert_eq!(status(&r, USER), 200);
    assert_eq!(status(&r, "v:Yy8!longEnough"), 200);
    // Each remove swaps its marker once; fail the second after the first lands.
    let holds = r.store.hold_next(S3Op::Put, 2);
    holds[0].release(Release::Land);
    holds[1].release(Release::Fail);
    let reply = call(
        &r,
        Some(ADMIN),
        "PATCH",
        &format!("{API}/internalusers"),
        Some(r#"[{"op":"remove","path":"/u"},{"op":"remove","path":"/v"}]"#),
    );
    assert_eq!(reply.0, 500, "{reply:?}");
    let before = r.store.meter().total();
    assert_eq!(status(&r, USER), 401, "first revocation committed");
    oss_testkit::budget::check(
        "security.revoke.partial_reload.requests",
        r.store.meter().total() - before,
        "one delete committed, second failed",
    );
    assert_eq!(
        status(&r, "v:Yy8!longEnough"),
        200,
        "second revocation failed"
    );
}

// docs/specs/security-local-revocation AC-4
#[test]
fn a_bulk_patch_invalidates_once_at_its_outcome_without_per_document_reloads() {
    use oss_blob::emulator::hold::Release;
    use std::time::Duration;
    let r = rig();
    make_user(&r, "u", "Zz9!longEnough");
    make_user(&r, "v", "Yy8!longEnough");
    assert_eq!(status(&r, USER), 200);
    let holds = r.store.hold_next(S3Op::Put, 2);
    holds[0].release(Release::Land);
    std::thread::scope(|threads| {
        let patch = threads.spawn(|| {
            call(
                &r,
                Some(ADMIN),
                "PATCH",
                &format!("{API}/internalusers"),
                Some(r#"[{"op":"remove","path":"/u"},{"op":"remove","path":"/v"}]"#),
            )
        });
        let arrived = holds[1].wait_arrived(Duration::from_secs(5));
        if !arrived {
            holds[1].release(Release::Fail);
        }
        assert!(arrived, "second document mutation reached the emulator");
        let before = r.store.meter().total();
        let reply = status(&r, USER);
        let during = r.store.meter().total() - before;
        // Release before assertions so a failing test cannot pin the server.
        holds[1].release(Release::Land);
        let reply_patch = patch.join().expect("patch thread");
        assert_eq!(
            reply, 200,
            "an overlapping request can use the prior snapshot"
        );
        assert_eq!(during, 0, "no policy reload between documents");
        assert_eq!(reply_patch.0, 200, "{reply_patch:?}");
    });
    let before = r.store.meter().total();
    assert_eq!(status(&r, USER), 401);
    oss_testkit::budget::check(
        "security.revoke.bulk_reload.requests",
        r.store.meter().total() - before,
        "one lazy reload after the batch",
    );
}

// docs/specs/security-local-revocation AC-4
#[test]
fn revocation_and_recovery_keep_the_request_and_byte_budget() {
    let r = rig();
    let meter = r.store.meter();
    // No documents yet: exactly five marker GETs, no body bytes.
    assert_eq!(status(&r, ADMIN), 200);
    oss_testkit::budget::check(
        "security.snapshot.cold.requests",
        meter.total(),
        "empty policy",
    );
    assert_eq!(meter.bytes_read(), 0);
    make_user(&r, "u", "Zz9!longEnough");
    make_user(&r, "v", "Yy8!longEnough");
    assert_eq!(status(&r, USER), 200);
    let warm = meter.total();
    let read = meter.bytes_read();
    let written = meter.bytes_written();
    for _ in 0..20 {
        assert_eq!(status(&r, USER), 200);
    }
    oss_testkit::budget::check(
        "security.snapshot.warm.requests",
        meter.total() - warm,
        "20 logins",
    );
    assert_eq!(meter.bytes_read(), read);
    assert_eq!(meter.bytes_written(), written);
    let before = meter.total();
    let before_written = meter.bytes_written();
    assert_eq!(
        call(
            &r,
            Some(ADMIN),
            "DELETE",
            &format!("{API}/internalusers/u"),
            None
        )
        .0,
        200
    );
    oss_testkit::budget::check(
        "security.revoke.requests",
        meter.total() - before,
        "marker GET, swap, delete",
    );
    let new_marker_bytes = meter.bytes_written() - before_written;
    assert!(new_marker_bytes > 0);
    down(&r, true);
    let before = meter.total();
    let read = meter.bytes_read();
    let written = meter.bytes_written();
    assert_eq!(status(&r, USER), 503);
    oss_testkit::budget::check(
        "security.reload.failed.requests",
        meter.total() - before,
        "first marker fails",
    );
    assert_eq!(meter.bytes_read(), read);
    assert_eq!(meter.bytes_written(), written);
    let before = meter.total();
    for _ in 0..20 {
        assert_eq!(status(&r, USER), 503);
    }
    oss_testkit::budget::check(
        "security.reload.backoff.requests",
        meter.total() - before,
        "20 refused logins",
    );
    down(&r, false);
    r.now.fetch_add(1_000, Ordering::SeqCst);
    let before = meter.total();
    assert_eq!(status(&r, USER), 401);
    oss_testkit::budget::check(
        "security.reload.recovery.requests",
        meter.total() - before,
        "five markers; v's content reused",
    );
    assert_eq!(
        meter.bytes_read() - read,
        new_marker_bytes,
        "only the changed marker's bytes"
    );
    assert_eq!(meter.bytes_written(), written);
    assert_eq!(
        status(&r, "v:Yy8!longEnough"),
        200,
        "unrelated principal stays valid"
    );
    let before = meter.total();
    r.now.fetch_add(100 * INTERVAL, Ordering::SeqCst);
    oss_testkit::budget::check(
        "security.snapshot.idle.requests",
        meter.total() - before,
        "idle time only",
    );
    assert_eq!(meter.count(S3Op::List), 0);
    assert_eq!(meter.count(S3Op::Head), 0);
    assert_eq!(meter.count(S3Op::GetRange), 0);
}
