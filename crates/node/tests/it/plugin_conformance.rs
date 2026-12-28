//! The conformance suite (docs/specs/plugin-system AC-21): one plugin
//! behaviour written four times, linked into the node, as a library built
//! with the SDK, as a WASM module and as a gRPC process, and the same calls
//! through each give the same answer or the same failure.
//!
//! The behaviour: `echo:<bytes>` answers the bytes, or the output-too-large
//! status when they are over the caller's ceiling; `fail` refuses the input
//! with the detail `no good`; anything else is an unsupported input. A
//! `lifecycle` event, delivered as the node delivers one, answers nothing; a
//! point the plugin does not declare is unsupported.

#![cfg(all(
    feature = "extensions",
    feature = "plugins-native",
    feature = "plugins-grpc"
))]

use std::collections::HashMap;
use std::sync::{Arc, Once};

use bytes::Bytes;
use oss_ext::native::NativeInstance;
use oss_ext::{CallError, FailureKind, Status};
use oss_ext_grpc::wire::{
    CALL_PATH, DESCRIBE_PATH, encode_call_response, encode_describe_response, frame,
    parse_call_request,
};
use oss_ext_wasm::{Host, HostConfig, Unbounded};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::plugins::{Policy, WasmPlugin, load_grpc, load_libraries};

/// The behaviour every form implements.
fn behave(point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, (Status, &'static [u8])> {
    if point == "lifecycle" {
        return Ok(Vec::new());
    }
    if let Some(bytes) = input.strip_prefix(b"echo:") {
        if bytes.len() > max_out {
            return Err((Status::BufferTooSmall, b""));
        }
        return Ok(bytes.to_vec());
    }
    if input == b"fail" {
        return Err((Status::InvalidArgument, b"no good"));
    }
    Err((Status::Unsupported, b""))
}

/// The form linked into the node.
struct Linked;

impl NativeInstance for Linked {
    fn manifest(&self) -> Vec<u8> {
        br#"{"plugin":{"id":"conform","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1},{"name":"lifecycle","version":1}]}"#.to_vec()
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        if point != "rest" && point != "lifecycle" {
            return Err(CallError::from_status(Status::Unsupported, b""));
        }
        behave(point, input, max_out).map_err(|(s, d)| CallError::from_status(s, d))
    }
}

/// The form built with the SDK: `plugins/sdk-echo`, loaded through the policy.
fn library() -> Arc<dyn NativeInstance> {
    static BUILD: Once = Once::new();
    // A plain `cargo build` puts the fixture in the target directory's dev
    // profile; the test binary's own path depends on Cargo's build layout.
    let target = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .parent()
        .expect("target dir")
        .to_path_buf();
    let profile = target.join("debug");
    BUILD.call_once(|| {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "oss-plugin-sdk-echo", "--target-dir"])
            .arg(&target)
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the SDK library builds");
    });
    let path = profile.join("liboss_plugin_sdk_echo.so");
    let hash = ring::digest::digest(&ring::digest::SHA256, &std::fs::read(&path).expect("read"))
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let dir = std::env::temp_dir().join(format!("oss-conform-{}", std::process::id()));
    let text = format!(
        r#"{{"plugins":[{{"id":"sdkecho","tier":"native","library":"{}","sha256":"{hash}"}}]}}"#,
        path.display()
    );
    let mut loaded = load_libraries(&Policy::parse(&text).expect("policy"), &dir);
    loaded.remove("sdkecho").expect("loaded")
}

/// The form as a WASM module: the behaviour in WAT.
fn wasm() -> Arc<dyn NativeInstance> {
    const IN: u32 = 65_536;
    const OUT: u32 = 131_072;
    const NO_GOOD: u32 = 8192;
    let desc = r#"{"name":"conform","version":"1.0.0","abi":"1.0","io_bytes":4096,"max_concurrent_calls":4,"points":[{"id":"rest","version":"1.0.0"},{"id":"lifecycle","version":"1.0.0"}]}"#;
    let escaped: String = desc.bytes().map(|b| format!("\\{b:02x}")).collect();
    let text = format!(
        r#"(module
  (memory (export "memory") 4)
  (data (i32.const 0) "{escaped}")
  (data (i32.const {NO_GOOD}) "no good")
  (global $len (mut i32) (i32.const 0))
  (func (export "oss_abi_version") (result i32) (i32.const 65536))
  (func (export "oss_describe") (result i32)
    (memory.copy (i32.const {OUT}) (i32.const 0) (i32.const {dlen})) (i32.const {dlen}))
  (func (export "oss_input_region") (result i32) (i32.const {IN}))
  (func (export "oss_output_region") (result i32) (i32.const {OUT}))
  (func (export "oss_result_len") (result i32) (global.get $len))
  (func (export "oss_call") (param $point i32) (param $len i32) (param $cap i32) (result i32)
    (local $n i32)
    (if (i32.eq (local.get $point) (i32.const 1))
      (then (global.set $len (i32.const 0)) (return (i32.const 0))))
    (if (i32.and
          (i32.ge_u (local.get $len) (i32.const 5))
          (i32.and
            (i32.eq (i32.load (i32.const {IN})) (i32.const 0x6f686365))
            (i32.eq (i32.load8_u (i32.const {colon})) (i32.const 0x3a))))
      (then
        (local.set $n (i32.sub (local.get $len) (i32.const 5)))
        (global.set $len (local.get $n))
        (if (i32.gt_u (local.get $n) (local.get $cap))
          (then (return (i32.const -1))))
        (memory.copy (i32.const {OUT}) (i32.const {body}) (local.get $n))
        (return (i32.const 0))))
    (if (i32.and
          (i32.eq (local.get $len) (i32.const 4))
          (i32.eq (i32.load (i32.const {IN})) (i32.const 0x6c696166)))
      (then
        (memory.copy (i32.const {OUT}) (i32.const {NO_GOOD}) (i32.const 7))
        (global.set $len (i32.const 7))
        (return (i32.const -2))))
    (global.set $len (i32.const 0))
    (i32.const -3)))"#,
        dlen = desc.len(),
        colon = IN + 4,
        body = IN + 5,
    );
    let bytes = wat::parse_str(text).expect("valid WAT");
    let loaded = Host::new(HostConfig::default())
        .load(&bytes, Arc::new(Unbounded))
        .expect("loads");
    Arc::new(WasmPlugin::new(loaded))
}

/// The form as a gRPC process on a Unix socket.
fn grpc() -> Arc<dyn NativeInstance> {
    let path = std::env::temp_dir().join(format!("oss-conform-{}.sock", std::process::id()));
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
                        let path = request.uri().path().to_owned();
                        let mut body = request.into_body();
                        let mut got = Vec::new();
                        while let Some(Ok(chunk)) = body.data().await {
                            let _ = body.flow_control().release_capacity(chunk.len());
                            got.extend_from_slice(&chunk);
                        }
                        let answer = if path == DESCRIBE_PATH {
                            encode_describe_response(
                                br#"{"plugin":{"id":"conform","version":"1.0.0","api":"1.0"},"points":[{"name":"rest","version":1},{"name":"lifecycle","version":1}]}"#,
                            )
                        } else {
                            assert_eq!(path, CALL_PATH);
                            let r = parse_call_request(&got[5..], usize::MAX).expect("request");
                            match behave(r.point, r.input, r.max_out) {
                                Ok(out) => encode_call_response(0, &out, b""),
                                Err((s, detail)) => {
                                    encode_call_response(s.code().unsigned_abs(), b"", detail)
                                }
                            }
                        };
                        let response = http::Response::builder()
                            .status(200)
                            .header("content-type", "application/grpc")
                            .body(())
                            .expect("response");
                        let mut send = respond.send_response(response, false).expect("send");
                        send.send_data(Bytes::from(frame(&answer)), false).expect("data");
                        let mut trailers = http::HeaderMap::new();
                        trailers.insert("grpc-status", "0".parse().expect("value"));
                        send.send_trailers(trailers).expect("trailers");
                    }
                });
            }
        });
    });
    up_rx.recv().expect("server up");
    let text = format!(
        r#"{{"plugins":[{{"id":"conform","tier":"grpc","socket":"{}","deadline_ms":2000}}]}}"#,
        path.display()
    );
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Extensions, 8 << 20)
            .expect("fits"),
    );
    let mut loaded = load_grpc(&Policy::parse(&text).expect("policy"), &budget);
    loaded.remove("conform").expect("loaded")
}

/// What a caller sees of an answer: the bytes, or the failure's HTTP status,
/// kind and detail.
fn seen(r: &Result<Vec<u8>, CallError>) -> Result<Vec<u8>, (u16, FailureKind, String)> {
    r.clone()
        .map_err(|e| (e.http_status(), e.kind(), e.detail().to_owned()))
}

// docs/specs/plugin-system AC-21: the same calls through every form give the same answers.
#[test]
fn every_tier_gives_the_same_answer_for_the_same_call() {
    let forms: HashMap<&str, Arc<dyn NativeInstance>> = HashMap::from([
        ("linked", Arc::new(Linked) as Arc<dyn NativeInstance>),
        ("library", library()),
        ("wasm", wasm()),
        ("grpc", grpc()),
    ]);
    let calls: [(&[u8], usize); 6] = [
        (b"echo:hello", 64),
        (b"echo:", 64),
        (b"echo:exactly8", 8),
        (b"echo:nine bytes", 8),
        (b"fail", 64),
        (b"what", 64),
    ];
    for (input, max_out) in calls {
        let want = seen(&Linked.call("rest", input, max_out));
        for (name, form) in &forms {
            let got = seen(&form.call("rest", input, max_out));
            assert_eq!(
                got,
                want,
                "{name} on {:?} with a ceiling of {max_out}",
                String::from_utf8_lossy(input)
            );
        }
    }
    // A lifecycle event as the node delivers one: its bytes, a ceiling of 0.
    let event = oss_ext::lifecycle::Event {
        kind: "index.created".into(),
        tenant: "t1".into(),
        index: "logs".into(),
        at_ms: 1_700_000_000_000,
        data: String::new(),
    }
    .encode();
    for (point, input, max_out, want) in [
        ("lifecycle", &event[..], 0, Ok(Vec::new())),
        (
            "ingest",
            &b"echo:x"[..],
            64,
            Err((502, FailureKind::Unsupported, String::new())),
        ),
    ] {
        assert_eq!(seen(&Linked.call(point, input, max_out)), want, "{point}");
        for (name, form) in &forms {
            assert_eq!(
                seen(&form.call(point, input, max_out)),
                want,
                "{name} on {point}"
            );
        }
    }
    // The answers are the behaviour's, not only equal to each other.
    assert_eq!(
        seen(&Linked.call("rest", b"echo:hello", 64)),
        Ok(b"hello".to_vec())
    );
    assert_eq!(seen(&Linked.call("rest", b"fail", 64)).unwrap_err().0, 400);
}
