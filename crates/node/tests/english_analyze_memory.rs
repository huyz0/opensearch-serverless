//! The native English setup fits its charged bytes through the real route.

#![cfg(feature = "reader")]
#[path = "english_analyze_rig/mod.rs"]
mod rig;
mod support;

use oss_blob::BlobStore;
use oss_node::search_modules::native_english::{CLASSIC_SETUP_BYTES, SETUP_BYTES};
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
    // Use the same process-wide allocator serially. Include classic's
    // lazy table load and a skipped token beyond the initial scanner size.
    for (name, text, limit) in [
        ("simple", "Fox-42".to_owned(), SETUP_BYTES),
        ("whitespace", "Fox-42".to_owned(), SETUP_BYTES),
        ("stop", "The Fox".to_owned(), SETUP_BYTES),
        ("classic", "U.S.A.".to_owned(), CLASSIC_SETUP_BYTES),
        (
            "classic",
            "X".repeat(131_073),
            CLASSIC_SETUP_BYTES + 9 * 131_073,
        ),
    ] {
        let input = serde_json::json!({"analyzer": name,"text":text}).to_string();
        let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
        let padding = vec![0_u8; gap.saturating_add(4096)];
        let window = PeakWindow::start(&ALLOC);
        let reply = support::request(
            rig.server.local_addr(),
            "POST",
            "/_analyze",
            Some(input.as_bytes()),
        );
        assert_eq!(reply.status, 200, "{}", reply.text());
        let peak = window.peak_bytes();
        eprintln!("{name} peak {peak}, bound {limit}");
        assert!(peak <= limit, "{name}: {peak} exceeds {limit}");
        drop(padding);
    }
    large_input_growth_stays_within_actual_request_reservations(&rig);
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
    let input = serde_json::json!({"analyzer":"english", "text":[
        "the ".repeat(256), "the ".repeat(16_383), "the ".repeat(16_384),
        "the ".repeat(24_576), "the ".repeat(max_text_bytes / 4)
    ]})
    .to_string()
    .into_bytes();
    observed.store(0, Ordering::Relaxed);
    let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
    assert!(gap < 2 << 20, "unexpected previous temporary heap: {gap}");
    let padding = vec![0_u8; gap.saturating_add(4096)];
    let window = PeakWindow::start(&ALLOC);
    for _ in 0..2 {
        let reply = support::request(server.local_addr(), "POST", "/_analyze", Some(&input));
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
        "large English HTTP peak upper bound {peak}, actual combined request reservation {charged}, native portion {native_required}"
    );
    assert!(
        peak <= charged,
        "actual HTTP heap {peak} exceeds charged request bytes {charged}"
    );
    assert_eq!(rig.service.open_indexes(), 0);
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
    for op in oss_blob::S3Op::ALL {
        assert_eq!(rig.store.store().meter().count(op), 0);
    }
    drop(padding);
}
