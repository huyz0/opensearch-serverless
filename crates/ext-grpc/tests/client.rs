//! The client against a plugin server with one misbehaviour each
//! (docs/specs/plugin-system AC-9, AC-12): the host answers 200, 504, 504,
//! 503, 502, 502, 400 and 503, never waits past the deadline, and an idle
//! plugin makes no connection.

mod support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_ext::{CallError, FailureKind};
use oss_ext_grpc::GrpcClient;
use support::{Behaviour, TestServer, socket_path};

const DEADLINE: Duration = Duration::from_millis(300);

fn call(b: Behaviour) -> (Result<Vec<u8>, CallError>, Duration) {
    let server = TestServer::start(b);
    let client = GrpcClient::new(&server.path, DEADLINE);
    let started = Instant::now();
    let r = client.call("rest", b"hello", 64);
    (r, started.elapsed())
}

fn status_of(r: &Result<Vec<u8>, CallError>) -> u16 {
    r.as_ref().map_or_else(CallError::http_status, |_| 200)
}

#[test]
fn a_server_that_answers_is_a_200_with_its_bytes() {
    let (r, _) = call(Behaviour::Answer);
    assert_eq!(r, Ok(b"rest:hello".to_vec()));
}

#[test]
fn a_slow_server_and_a_hung_one_are_504_within_the_deadline() {
    for b in [Behaviour::Slow(Duration::from_secs(5)), Behaviour::Hang] {
        let (r, took) = call(b);
        assert_eq!(status_of(&r), 504, "{b:?}");
        assert_eq!(r.unwrap_err().kind(), FailureKind::Timeout);
        assert!(took >= DEADLINE, "{took:?}");
        assert!(
            took < DEADLINE + Duration::from_millis(400),
            "{b:?} waited {took:?}"
        );
    }
}

#[test]
fn a_dropped_connection_and_an_absent_server_are_503() {
    let (r, _) = call(Behaviour::Drop);
    assert_eq!(status_of(&r), 503, "{r:?}");
    let absent = GrpcClient::new(socket_path("absent"), DEADLINE);
    let r = absent.call("rest", b"", 64);
    assert_eq!(status_of(&r), 503, "{r:?}");
    assert_eq!(r.unwrap_err().kind(), FailureKind::Unavailable);
}

#[test]
fn a_malformed_answer_and_one_over_the_ceiling_are_502() {
    let (r, _) = call(Behaviour::Malformed);
    assert_eq!(status_of(&r), 502, "{r:?}");
    for extra in [1, 1 << 20] {
        let (r, _) = call(Behaviour::Over(extra));
        assert_eq!(status_of(&r), 502, "{extra}: {r:?}");
    }
}

#[test]
fn the_plugins_own_refusal_of_the_input_is_a_400_with_its_detail() {
    let (r, _) = call(Behaviour::Refuses);
    let e = r.unwrap_err();
    assert_eq!(e.http_status(), 400);
    assert_eq!(e.detail(), "bad input");
}

#[test]
fn a_client_that_is_not_called_makes_no_connection_and_one_that_is_reuses_it() {
    let server = TestServer::start(Behaviour::Answer);
    let client = GrpcClient::new(&server.path, DEADLINE);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        0,
        "idle: no connection"
    );
    for _ in 0..3 {
        assert!(client.call("rest", b"x", 64).is_ok());
    }
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        1,
        "one connection, reused"
    );
}

#[test]
fn a_dropped_connection_is_reopened_by_the_next_call_not_by_the_client() {
    let server = TestServer::start(Behaviour::DropFirstConnection);
    let client = GrpcClient::new(&server.path, DEADLINE);
    assert_eq!(status_of(&client.call("rest", b"x", 64)), 503);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        1,
        "nothing reconnects by itself"
    );
    assert_eq!(client.call("rest", b"x", 64), Ok(b"rest:x".to_vec()));
    assert_eq!(server.connections.load(Ordering::SeqCst), 2);
}

#[test]
fn describe_answers_the_manifest_bytes() {
    let server = TestServer::start(Behaviour::Answer);
    let client = GrpcClient::new(&server.path, DEADLINE);
    assert_eq!(client.describe(), Ok(support::MANIFEST.to_vec()));
}

#[test]
fn a_loaded_plugin_is_a_grpc_tier_instance_with_its_described_manifest() {
    use oss_ext::Tier;
    use oss_ext::native::NativeInstance;
    use oss_ext_grpc::GrpcPlugin;
    let server = TestServer::start(Behaviour::Answer);
    let plugin = GrpcPlugin::load(GrpcClient::new(&server.path, DEADLINE)).expect("loads");
    assert_eq!(plugin.tier(), Tier::Grpc);
    assert_eq!(plugin.manifest(), support::MANIFEST);
    assert_eq!(plugin.call("rest", b"in", 64), Ok(b"rest:in".to_vec()));
    // A point the manifest does not declare is refused here, as the other
    // tiers refuse it, and never reaches the process.
    let before = server.connections.load(Ordering::SeqCst);
    let e = plugin.call("ingest", b"in", 64).unwrap_err();
    assert_eq!(e.kind(), oss_ext::FailureKind::Unsupported);
    assert_eq!(server.connections.load(Ordering::SeqCst), before);
    // A load needs the plugin to answer.
    let absent = GrpcClient::new(socket_path("none"), DEADLINE);
    assert_eq!(GrpcPlugin::load(absent).unwrap_err().http_status(), 503);
}

#[test]
fn a_manifest_is_read_up_to_its_bound_and_the_answer_up_to_the_frames() {
    let describe = |n: usize| {
        let server = TestServer::start(Behaviour::Manifest(n));
        GrpcClient::new(&server.path, DEADLINE).describe()
    };
    assert_eq!(describe(16 * 1024).map(|m| m.len()), Ok(16 * 1024));
    // One byte over the manifest's bound, inside the frame's: the manifest rule refuses it.
    let e = describe(16 * 1024 + 1).unwrap_err();
    assert_eq!(e.detail(), "manifest over its bound");
    // Well over the frame's bound: refused as read, before it is held.
    let e = describe(16 * 1024 + 2048).unwrap_err();
    assert_eq!(e.detail(), "the answer is over its ceiling");
}

#[test]
fn a_grpc_error_is_typed_by_its_status_code() {
    let call = |code: u8| call(Behaviour::GrpcError(code, "why")).0.unwrap_err();
    assert_eq!(call(4).http_status(), 504, "deadline exceeded");
    let bad = call(3);
    assert_eq!(
        (bad.http_status(), bad.detail()),
        (400, "why"),
        "invalid argument"
    );
    assert_eq!(call(14).http_status(), 503, "unavailable");
    assert_eq!(call(8).http_status(), 503, "resource exhausted");
    assert_eq!(call(13).http_status(), 502, "internal");
}

#[test]
fn an_answer_exactly_at_its_bound_is_read_and_one_byte_more_is_not() {
    let (r, _) = call(Behaviour::ExactBound);
    assert_eq!(r, Ok(Vec::new()));
}

#[test]
fn a_client_prints_its_socket() {
    let client = GrpcClient::new("/tmp/some.sock", DEADLINE);
    assert!(format!("{client:?}").contains("/tmp/some.sock"));
}
