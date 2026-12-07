//! Escaped keyword and whitespace output stays inside the production request reservation.

use super::{ALLOC, PeakWindow, rig, support};
use oss_blob::BlobStore;
use std::io::{BufRead, Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn hash(mut state: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        state = (state ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
    }
    state
}

fn reply(addr: std::net::SocketAddr, input: &[u8]) -> (u16, usize, u64) {
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    write!(socket, "POST /_analyze HTTP/1.1\r\nhost: test\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n", input.len()).unwrap();
    socket.write_all(input).unwrap();
    let mut reader = std::io::BufReader::with_capacity(4096, socket);
    let mut line = String::new();
    assert!(reader.read_line(&mut line).unwrap() > 0);
    let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        assert!(line.len() < 4096);
    }
    let mut bytes = 0_usize;
    let mut digest = 0xcbf29ce484222325;
    let mut chunk = [0_u8; 4096];
    loop {
        let n = reader.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        bytes = bytes.saturating_add(n);
        digest = hash(digest, &chunk[..n]);
    }
    (status, bytes, digest)
}

fn input(analyzer: &str) -> Vec<u8> {
    let mut input = Vec::with_capacity(5 << 20);
    input.extend_from_slice(format!(r#"{{"analyzer":"{analyzer}","text":["#).as_bytes());
    for i in 0..3000 {
        if i != 0 {
            input.push(b',');
        }
        input.push(b'"');
        for _ in 0..255 {
            input.extend_from_slice(b"\\u0000");
        }
        input.push(b'"');
    }
    input.extend_from_slice(b"]}");
    input
}

// docs/specs/analyze-output-budget AC-3; docs/specs/native-core-analyze AC-2
pub(super) fn check(analyzers: &[&str]) {
    // All client inputs stay alive across one allocation window, so the
    // measurement never subtracts a prior input's deallocation.
    let inputs: Vec<_> = analyzers.iter().map(|name| (*name, input(name))).collect();
    let mut expected_bytes = 11_usize;
    let mut expected_hash = hash(0xcbf29ce484222325, br#"{"tokens":["#);
    let term = "\\u0000".repeat(255);
    for i in 0_usize..3000 {
        if i != 0 {
            expected_hash = hash(expected_hash, b",");
            expected_bytes = expected_bytes.saturating_add(1);
        }
        // Provisional oracle: both analyzers emit one unchanged NUL token per input,
        // UTF-16 offsets include the one-unit offset gap between values.
        let start = i.saturating_mul(256);
        let token = format!(
            r#"{{"token":"{term}","start_offset":{start},"end_offset":{},"type":"word","position":{i}}}"#,
            start.saturating_add(255)
        );
        expected_bytes = expected_bytes.saturating_add(token.len());
        expected_hash = hash(expected_hash, token.as_bytes());
    }
    expected_hash = hash(expected_hash, b"]}");
    expected_bytes = expected_bytes.saturating_add(2);

    let rig = rig::rig_with_total(None, 24 << 20, 40 << 20);
    let observed = Arc::new(AtomicUsize::new(0));
    let record = observed.clone();
    let service = rig.service.clone();
    let router = oss_rest::Router::new()
        .route(
            oss_rest::Method::Post,
            "/_analyze",
            &[],
            move |req: &mut oss_rest::Request<'_>, resp: &mut oss_rest::Response<'_>| {
                let result = service.handle_analyze(&mut *req, resp);
                record.store(req.body().reserved(), Ordering::Relaxed);
                result
            },
        )
        .unwrap();
    let server = oss_rest::Server::start(
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        oss_rest::ServerConfig {
            workers: 1,
            max_initial_line: 1024,
            max_header_bytes: 4096,
            write_buffer_size: 4096,
            body_buffers: 1,
            body_buffer_size: 4096,
            search_queue_size: 0,
            ..Default::default()
        },
        router,
        &rig.budget,
    )
    .unwrap();
    let gap = ALLOC.max_allocated().saturating_sub(ALLOC.allocated());
    assert!(gap < 2 << 20, "unexpected startup temporary heap: {gap}");
    let padding = vec![0_u8; gap.saturating_add(4096)];
    let window = PeakWindow::start(&ALLOC);
    for (name, input) in &inputs {
        for _ in 0..2 {
            let actual = reply(server.local_addr(), input);
            assert_eq!(actual, (200, expected_bytes, expected_hash));
        }
        let charged = observed.load(Ordering::Relaxed);
        let peak = window.peak_bytes();
        eprintln!("escaped {name} HTTP peak {peak}, retained request reservation {charged}");
        assert!(
            peak <= charged,
            "escaped output peak {peak} exceeds reservation {charged}"
        );
    }
    assert_eq!(rig.store.store().meter().bytes_read(), 0);
    for op in oss_blob::S3Op::ALL {
        assert_eq!(rig.store.store().meter().count(op), 0);
    }
    drop(padding);

    let low = rig::rig(None, 4 << 20);
    for (_, input) in &inputs {
        assert_eq!(reply(low.server.local_addr(), input).0, 429);
        let small = support::request(
            low.server.local_addr(),
            "POST",
            "/_analyze",
            Some(br#"{"text":"works"}"#),
        );
        assert_eq!(small.status, 200, "{}", small.text());
    }
}
