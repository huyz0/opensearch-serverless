//! The native English setup fits its charged bytes through the real route.

#![cfg(feature = "reader")]
#[path = "english_analyze_rig/escaped_output.rs"]
mod escaped_output;
#[path = "english_analyze_rig/mod.rs"]
mod rig;
mod support;

use oss_blob::BlobStore;
use oss_node::search_modules::native_english::SETUP_BYTES;
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();

// docs/specs/native-english-analyze AC-3
#[test]
fn cold_and_warm_english_http_setup_fit_the_fixed_reservation() {
    let rig = rig::rig(None, 8 << 20);
    let standard = support::request(
        rig.server.local_addr(),
        "POST",
        "/_analyze",
        Some(br#"{"text":"Running"}"#),
    );
    assert_eq!(standard.status, 200, "{}", standard.text());
    // Keep the startup window's released temporary bytes alive before opening
    // the measurement window. This makes its historical maximum no larger than
    // the new baseline; allocations during the request remain fully measured.
    let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
    assert!(gap < 2 << 20, "unexpected startup temporary heap: {gap}");
    let padding = vec![0_u8; gap.saturating_add(4096)];
    let window = PeakWindow::start(&ALLOC);
    let input = br#"{"analyzer":"english","text":"The runner's ponies are running quickly"}"#;
    for method in ["POST", "GET"] {
        let reply = support::request(rig.server.local_addr(), method, "/_analyze", Some(input));
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert!(reply.text().contains("quickli"), "{}", reply.text());
    }
    assert_eq!(rig.service.open_indexes(), 0);
    assert_eq!(rig.budget.in_use(oss_mem::Pool::OpenIndexes), 0);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
    for op in oss_blob::S3Op::ALL {
        assert_eq!(rig.store.store().meter().count(op), 0);
    }
    let peak = window.peak_bytes();
    eprintln!("native English HTTP setup peak upper bound {peak}, reservation {SETUP_BYTES}");
    assert!(
        peak <= SETUP_BYTES,
        "actual setup needs {peak} but reserved {SETUP_BYTES}"
    );
    drop(padding);
    for name in ["simple", "whitespace", "stop"] {
        core_setup_fits_the_fixed_reservation(&rig, name);
    }
    large_input_growth_stays_within_actual_request_reservations(&rig);
    escaped_output::check(&["keyword", "whitespace"]);
}

// docs/specs/native-core-analyze AC-2
fn core_setup_fits_the_fixed_reservation(rig: &rig::Rig, name: &str) {
    let input = serde_json::json!({"analyzer":name,"text":"Quick fox"}).to_string();
    let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
    assert!(gap < 2 << 20, "unexpected previous temporary heap: {gap}");
    let padding = vec![0_u8; gap.saturating_add(4096)];
    let window = PeakWindow::start(&ALLOC);
    for method in ["POST", "GET"] {
        let reply = support::request(
            rig.server.local_addr(),
            method,
            "/_analyze",
            Some(input.as_bytes()),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        let value: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
        assert_eq!(value["tokens"].as_array().unwrap().len(), 2);
        assert_eq!(
            value["tokens"][0]["token"],
            if name == "whitespace" {
                "Quick"
            } else {
                "quick"
            }
        );
        assert_eq!(value["tokens"][1]["token"], "fox");
    }
    let peak = window.peak_bytes();
    eprintln!("native {name} HTTP setup peak upper bound {peak}, reservation {SETUP_BYTES}");
    assert!(
        peak <= SETUP_BYTES,
        "{name} actual setup {peak} exceeds {SETUP_BYTES}"
    );
    drop(padding);
}

fn large_input_growth_stays_within_actual_request_reservations(rig: &rig::Rig) {
    use oss_rest::{Method, Router, Server, ServerConfig};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let observed = Arc::new(AtomicUsize::new(0));
    let record = observed.clone();
    let service = rig.service.clone();
    let router = Router::new()
        .route(
            Method::Post,
            "/_analyze",
            &[],
            move |req: &mut oss_rest::Request<'_>, resp: &mut oss_rest::Response<'_>| {
                let result = service.handle_analyze(&mut *req, resp);
                record.fetch_max(req.body().reserved(), Ordering::Relaxed);
                result
            },
        )
        .unwrap();
    // Observe the actual production handler's cumulative body reservations;
    // all input/recorder, native-reader and response charges are retained until
    // this request ends. The HTTP client reads to connection close afterward.
    let server = Server::start(
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        ServerConfig {
            workers: 1,
            body_buffers: 1,
            body_buffer_size: 4096,
            search_queue_size: 0,
            ..ServerConfig::default()
        },
        router,
        &rig.budget,
    )
    .unwrap();
    let warm = support::request(
        server.local_addr(),
        "POST",
        "/_analyze",
        Some(br#"{"text":"warm"}"#),
    );
    assert_eq!(warm.status, 200, "{}", warm.text());
    let max_text_bytes = 128_usize << 10;
    // Hold every client input and the server for the whole measurement. Reusing
    // this baseline avoids accumulating padding for the process-wide maximum.
    let inputs = [
        ("english", "the "),
        ("simple", "123 "),
        ("whitespace", "    "),
        ("stop", "the "),
    ]
    .map(|(name, empty_word)| {
        let input = serde_json::json!({"analyzer":name, "text":[
            empty_word.repeat(256), empty_word.repeat(16_383), empty_word.repeat(16_384),
            empty_word.repeat(24_576), empty_word.repeat(max_text_bytes / 4)
        ]})
        .to_string()
        .into_bytes();
        (name, input)
    });
    let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
    assert!(gap < 2 << 20, "unexpected previous temporary heap: {gap}");
    let padding = vec![0_u8; gap.saturating_add(4096)];
    let window = PeakWindow::start(&ALLOC);
    for (name, input) in &inputs {
        observed.store(0, Ordering::Relaxed);
        for _ in 0..2 {
            let reply = support::request(server.local_addr(), "POST", "/_analyze", Some(input));
            assert_eq!(reply.status, 200, "{}", reply.text());
            assert_eq!(reply.text(), r#"{"tokens":[]}"#);
        }
        let charged = observed.load(Ordering::Relaxed);
        let native_required = SETUP_BYTES.saturating_add(max_text_bytes.saturating_mul(3));
        assert!(
            charged >= native_required,
            "missing native input reservation: {charged}"
        );
        let peak = window.peak_bytes();
        eprintln!(
            "large {name} HTTP peak upper bound {peak}, actual combined request reservation {charged}, native portion {native_required}"
        );
        assert!(
            peak <= charged,
            "actual HTTP heap {peak} exceeds charged request bytes {charged}"
        );
    }
    assert_eq!(rig.service.open_indexes(), 0);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
    for op in oss_blob::S3Op::ALL {
        assert_eq!(rig.store.store().meter().count(op), 0);
    }
    drop(padding);
}
