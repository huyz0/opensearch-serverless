//! Hostile plugins per tier, soaked (docs/specs/plugin-system section 7): a
//! WASM module that spins, a gRPC process that never answers and a library
//! that panics, each called 200 times through the guard the registry puts
//! around every plugin. Every call fails with the tier's typed status or the
//! open breaker's 503, never hangs past its bound, and once the breaker's
//! opening has passed a good call is served again.

#![cfg(all(
    feature = "extensions",
    feature = "plugins-native",
    feature = "plugins-grpc"
))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use oss_ext::breaker::{BreakerConfig, BreakerState};
use oss_ext::native::{Guard, NativeInstance};
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use oss_ext_wasm::{Host, HostConfig, Unbounded};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::plugins::{Policy, WasmPlugin, load_grpc, load_libraries};

const CALLS: u64 = 200;

/// Calls `plugin` with `hostile` [`CALLS`] times through a fresh guard on a
/// clock that moves 10 ms a call; answers the statuses seen, how long it
/// took, whether another tenant's good call was served meanwhile, and whether
/// a good call is served after the breaker's longest opening.
fn soak(plugin: &dyn NativeInstance, hostile: &[u8]) -> (BTreeMap<u16, u64>, Duration, bool, bool) {
    let config = BreakerConfig::default();
    let guard = Guard::new(config, 7);
    let clock = AtomicU64::new(0);
    let now = || clock.load(Ordering::SeqCst);
    let mut seen = BTreeMap::new();
    let started = Instant::now();
    for _ in 0..CALLS {
        clock.fetch_add(10, Ordering::SeqCst);
        let r = guard.call(plugin, "t", "rest", hostile, 64, now);
        let status = r.map_or_else(|e| e.http_status(), |_| 200);
        *seen.entry(status).or_insert(0) += 1;
    }
    let took = started.elapsed();
    let other = guard.call(plugin, "u", "rest", b"echo:ok", 64, now) == Ok(b"ok".to_vec());
    clock.fetch_add(config.max_open_ms.saturating_mul(2), Ordering::SeqCst);
    let mut served = false;
    for _ in 0..config.consecutive {
        clock.fetch_add(10, Ordering::SeqCst);
        if guard.call(plugin, "t", "rest", b"echo:ok", 64, now) == Ok(b"ok".to_vec()) {
            served = true;
            break;
        }
    }
    let closed =
        guard.state() == BreakerState::Closed && guard.tenant_state("t") == BreakerState::Closed;
    (seen, took, other, served && closed)
}

/// The hostile statuses of one tier: its own failure and the open breaker's.
fn only(seen: &BTreeMap<u16, u64>, typed: u16) {
    assert!(seen.get(&typed).copied().unwrap_or(0) >= 1, "{seen:?}");
    assert!(
        seen.get(&503).copied().unwrap_or(0) >= 1,
        "the breaker opened: {seen:?}"
    );
    assert!(
        seen.keys().all(|s| *s == typed || *s == 503),
        "only the tier's failure and the open breaker: {seen:?}"
    );
    assert_eq!(seen.values().sum::<u64>(), CALLS);
}

/// A module that spins forever on `spin` and echoes `echo:<bytes>`.
fn spinning_module() -> Arc<dyn NativeInstance> {
    const IN: u32 = 65_536;
    const OUT: u32 = 131_072;
    let desc = r#"{"name":"hostile","version":"1.0.0","abi":"1.0","io_bytes":4096,"max_concurrent_calls":4,"points":[{"id":"rest","version":"1.0.0"}]}"#;
    let escaped: String = desc.bytes().map(|b| format!("\\{b:02x}")).collect();
    let text = format!(
        r#"(module
  (memory (export "memory") 4)
  (data (i32.const 0) "{escaped}")
  (global $len (mut i32) (i32.const 0))
  (func (export "oss_abi_version") (result i32) (i32.const 65536))
  (func (export "oss_describe") (result i32)
    (memory.copy (i32.const {OUT}) (i32.const 0) (i32.const {dlen})) (i32.const {dlen}))
  (func (export "oss_input_region") (result i32) (i32.const {IN}))
  (func (export "oss_output_region") (result i32) (i32.const {OUT}))
  (func (export "oss_result_len") (result i32) (global.get $len))
  (func (export "oss_call") (param $point i32) (param $len i32) (param $cap i32) (result i32)
    (if (i32.eq (i32.load (i32.const {IN})) (i32.const 0x6e697073))
      (then (loop $forever (br $forever))))
    (global.set $len (i32.sub (local.get $len) (i32.const 5)))
    (memory.copy (i32.const {OUT}) (i32.const {body}) (global.get $len))
    (i32.const 0)))"#,
        dlen = desc.len(),
        body = IN + 5,
    );
    let bytes = wat::parse_str(text).expect("valid WAT");
    let loaded = Host::new(HostConfig::default())
        .load(&bytes, Arc::new(Unbounded))
        .expect("loads");
    Arc::new(WasmPlugin::new(loaded))
}

/// A gRPC process on a Unix socket that never answers `hang` and echoes
/// `echo:<bytes>`; calls have a deadline of 200 ms.
fn hanging_process() -> Arc<dyn NativeInstance> {
    let path = std::env::temp_dir().join(format!("oss-hostile-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (up_tx, up_rx) = std::sync::mpsc::sync_channel(1);
    let p = path.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::UnixListener::bind(&p).expect("bind");
            up_tx.send(()).expect("up");
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                tokio::spawn(async move {
                    let mut conn = h2::server::handshake(stream).await.expect("h2");
                    while let Some(Ok((request, mut respond))) = conn.accept().await {
                        tokio::spawn(async move {
                            let path = request.uri().path().to_owned();
                            let mut body = request.into_body();
                            let mut got = Vec::new();
                            while let Some(Ok(chunk)) = body.data().await {
                                let _ = body.flow_control().release_capacity(chunk.len());
                                got.extend_from_slice(&chunk);
                            }
                            let answer = if path == DESCRIBE_PATH {
                                encode_describe_response(
                                    br#"{"plugin":{"id":"hostile","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1}]}"#,
                                )
                            } else {
                                assert_eq!(path, CALL_PATH);
                                let r = parse_call_request(&got[5..], usize::MAX).expect("request");
                                if r.input == b"hang" {
                                    tokio::time::sleep(Duration::from_secs(3600)).await;
                                }
                                encode_call_response(0, r.input.strip_prefix(b"echo:").unwrap_or(b""), b"")
                            };
                            let response = http::Response::builder()
                                .status(200)
                                .header("content-type", "application/grpc")
                                .body(())
                                .expect("response");
                            let Ok(mut send) = respond.send_response(response, false) else {
                                return;
                            };
                            let _ = send.send_data(Bytes::from(frame(&answer)), false);
                            let mut trailers = http::HeaderMap::new();
                            trailers.insert("grpc-status", "0".parse().expect("value"));
                            let _ = send.send_trailers(trailers);
                        });
                    }
                });
            }
        });
    });
    up_rx.recv().expect("server up");
    let text = format!(
        r#"{{"plugins":[{{"id":"hostile","tier":"grpc","socket":"{}","deadline_ms":200}}]}}"#,
        path.display()
    );
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Extensions, 8 << 20)
            .expect("fits"),
    );
    let mut loaded = load_grpc(&Policy::parse(&text).expect("policy"), &budget);
    loaded.remove("hostile").expect("loaded")
}

/// The SDK library, which panics on `panic`.
fn panicking_library() -> Arc<dyn NativeInstance> {
    // A plain `cargo build` puts the fixture in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target dir")
        .to_path_buf();
    let profile = target.join("debug");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let status = std::process::Command::new(cargo)
        .args(["build", "-p", "oss-plugin-sdk-echo", "--target-dir"])
        .arg(&target)
        .status()
        .expect("cargo runs");
    assert!(status.success(), "the SDK library builds");
    let path = profile.join("liboss_plugin_sdk_echo.so");
    let hash = oss_ext_native::trust::hash_reader(std::fs::File::open(&path).expect("open"))
        .expect("hash");
    let dir = std::env::temp_dir().join(format!("oss-hostile-{}", std::process::id()));
    let text = format!(
        r#"{{"plugins":[{{"id":"sdkecho","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
        path.display()
    );
    let mut loaded = load_libraries(&Policy::parse(&text).expect("policy"), &dir);
    loaded.remove("sdkecho").expect("loaded")
}

#[test]
fn a_spinning_module_is_stopped_every_call_and_served_again_after_the_breaker() {
    let (seen, took, other, recovered) = soak(&*spinning_module(), b"spin");
    assert!(
        other,
        "AC-25: one tenant's spinning input leaves another tenant served"
    );
    // Fuel exhausted is a limit: 400 `plugin_failed`, counted by the breaker.
    only(&seen, 400);
    assert!(took < Duration::from_secs(20), "{took:?}");
    assert!(recovered, "a good call is served after the opening");
}

#[test]
fn a_process_that_never_answers_costs_its_deadline_until_the_breaker_opens() {
    let (seen, took, other, recovered) = soak(&*hanging_process(), b"hang");
    assert!(
        !other,
        "a process that does not answer is the plugin's own fault: closed to all"
    );
    only(&seen, 504);
    // Each call that reaches the process waits its 200 ms; the open breaker answers the rest at once.
    let waited = seen[&504];
    assert!(
        took >= Duration::from_millis(200 * waited),
        "{took:?} {seen:?}"
    );
    assert!(
        took < Duration::from_millis(200 * waited + 2000),
        "{took:?} {seen:?}"
    );
    assert!(recovered, "a good call is served after the opening");
}

/// Set in the child the next test starts: run the soak there.
const CHILD: &str = "OSS_HOSTILE_PANIC_CHILD";

// The soak runs in a child process with backtraces off: the library's own
// panic hook prints one per panic, and symbolising this test binary takes
// longer than any deadline worth testing.
#[test]
fn a_library_that_panics_every_call_still_serves_after_the_breaker() {
    if std::env::var_os(CHILD).is_some() {
        let (seen, took, other, recovered) = soak(&*panicking_library(), b"panic");
        assert!(
            other,
            "AC-25: one tenant's panicking input leaves another tenant served"
        );
        // The SDK catches the panic and answers the module-failure status: 400 `plugin_failed`.
        only(&seen, 400);
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(recovered, "a good call is served after the opening");
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().expect("test exe"))
        .args([
            "plugin_hostile::a_library_that_panics_every_call_still_serves_after_the_breaker",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .env("RUST_BACKTRACE", "0")
        .output()
        .expect("child runs");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains("1 passed"),
        "the soak ran in the child: {text}"
    );
}
