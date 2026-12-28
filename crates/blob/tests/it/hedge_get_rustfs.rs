//! docs/specs/blob-get-hedge AC-12 against a real S3 implementation: the
//! hedge over `S3Store` talking to a RustFS binary on loopback, with a seeded
//! latency tail injected in front of each GET. Runs only when `RUSTFS_BIN`
//! names the binary and `--ignored` is given; nothing reaches beyond
//! 127.0.0.1 and never real S3. Provisional: loopback RustFS, WSL2-class box.
//!
//! `RUSTFS_BIN=/path/rustfs cargo test -p oss-blob --release --features emulator --test it hedge_get_rustfs:: -- --ignored --nocapture`

// ARITH: sizes and counts here are small bench constants.
#![allow(clippy::arithmetic_side_effects, clippy::print_stdout)]

use crate::hedge_bench;

use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant, SystemTime};

use hedge_bench::{BASE_MS, GETS, JITTER_MS, OBJECT, RANGE, Slow, TAIL_MS, THREADS, report, run};
use oss_blob::s3::sigv4::{self, Credentials, Scope, UNSIGNED_PAYLOAD};
use oss_blob::{BlobStore, S3Config, S3Store, SliceSource};

const ACCESS: &str = "rustfsadmin";
const SECRET: &str = "rustfsadmin";
const BUCKET: &str = "oss-blob-hedge";
const REGION: &str = "us-east-1";

/// The RustFS process, killed when the test ends however it ends.
struct RustFs(Child);

impl Drop for RustFs {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Creates the bucket with one signed request, as a provisioning step
/// outside the store's interface. RustFS listens before it serves, so a 503
/// is retried for up to 30 seconds.
fn create_bucket(endpoint: &str, host: &str) {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .proxy(None)
            .build(),
    );
    let started = Instant::now();
    loop {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let date = sigv4::amz_date(now);
        let headers = [
            ("host", host),
            ("x-amz-content-sha256", UNSIGNED_PAYLOAD),
            ("x-amz-date", date.as_str()),
        ];
        let path = format!("/{BUCKET}");
        let canonical = sigv4::canonical_request("PUT", &path, "", &headers, UNSIGNED_PAYLOAD);
        let scope = Scope {
            date: &date[..8],
            region: REGION,
            service: "s3",
        };
        let auth =
            sigv4::authorization(&Credentials::new(ACCESS, SECRET), &scope, &date, &canonical);
        let status = agent
            .put(&format!("{endpoint}{path}"))
            .header("x-amz-content-sha256", UNSIGNED_PAYLOAD)
            .header("x-amz-date", &date)
            .header("authorization", &auth)
            .send_empty()
            .unwrap()
            .status()
            .as_u16();
        if status == 200 {
            return;
        }
        assert!(
            status == 503 && started.elapsed() < Duration::from_secs(30),
            "create bucket: {status}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn store(endpoint: &str, tail_per_mille: u64) -> Arc<Slow<S3Store>> {
    let s3 = S3Store::new(S3Config::new(
        endpoint,
        BUCKET,
        REGION,
        Credentials::new(ACCESS, SECRET),
    ))
    .unwrap();
    let data: Vec<u8> = (0..OBJECT).map(|i| (i % 253) as u8).collect();
    s3.put("o", &mut SliceSource::new(&data), &mut vec![0u8; 64 << 10])
        .unwrap();
    Arc::new(Slow {
        inner: s3,
        next: AtomicU64::new(0),
        tail_per_mille,
    })
}

#[test]
#[ignore = "a measurement, run on request"]
fn hedged_gets_against_rustfs_with_a_slow_tail() {
    let Some(bin) = std::env::var_os("RUSTFS_BIN") else {
        eprintln!("skipped: set RUSTFS_BIN to a RustFS binary to run this test");
        return;
    };
    let dir = std::env::temp_dir().join(format!("oss-blob-hedge-rustfs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let port = free_port();
    let host = format!("127.0.0.1:{port}");
    let _rustfs = RustFs(
        Command::new(bin)
            .arg(&dir)
            .env("RUSTFS_ADDRESS", &host)
            .env("RUSTFS_VOLUMES", &dir)
            .env("RUSTFS_ACCESS_KEY", ACCESS)
            .env("RUSTFS_SECRET_KEY", SECRET)
            .env("RUSTFS_CONSOLE_ENABLE", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("RUSTFS_BIN starts"),
    );
    let started = Instant::now();
    while TcpStream::connect(&host).is_err() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "RustFS did not listen"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let endpoint = format!("http://{host}");
    create_bucket(&endpoint, &host);
    println!(
        "{GETS} ranged GETs of {} KiB, {THREADS} threads, RustFS on loopback plus {BASE_MS}+{JITTER_MS} ms, tail {TAIL_MS} ms (provisional)",
        RANGE >> 10
    );
    for tail in [20u64, 100] {
        let off = run(store(&endpoint, tail), false);
        let on = run(store(&endpoint, tail), true);
        report(&format!("tail {}%", tail / 10), &off, &on);
        if tail <= 50 {
            assert!(on.p99 < off.p99, "hedging cuts p99");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
