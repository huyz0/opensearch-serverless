#![allow(missing_docs)]
//! Packed vector admission and mapping through the public gRPC listener, with a counting allocator.
mod support;

use oss_edge::{Edge, EdgeConfig};
use oss_testkit::{CountingAllocator, PeakWindow, counting_allocator};
use std::sync::Arc;
use support::{State, WORKERS, grpc_call, grpc_frame, h2c, start_with};

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();
const SEARCH: &str = "/org.opensearch.protobufs.services.SearchService/Search";
const LIMIT: usize = 1 << 20;
const NO_HITS: &str = r#"{"took":1,"timed_out":false,"_shards":{"total":1,"successful":1,"failed":0},"hits":{"total":{"value":0,"relation":"eq"},"max_score":null,"hits":[]}}"#;

fn varint(out: &mut Vec<u8>, mut value: usize) {
    while value >= 128 {
        out.push(u8::try_from(value & 127).expect("seven bits") | 128);
        value >>= 7;
    }
    out.push(u8::try_from(value).expect("seven bits"));
}

fn wrapped(tag: usize, payload: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len().saturating_add(16));
    varint(&mut out, tag);
    varint(&mut out, payload.len());
    out.extend_from_slice(&payload);
    out
}

fn knn(components: usize) -> Vec<u8> {
    let mut out = vec![0x0a, 1, b'v', 0x12];
    varint(&mut out, components.checked_mul(4).expect("test size"));
    let values = [f32::MAX, f32::MIN_POSITIVE, -1.0e-30, f32::MIN];
    for i in 0..components {
        out.extend_from_slice(&values[i % 4].to_le_bytes());
    }
    out.extend_from_slice(&[0x18, 1]);
    wrapped(194, out)
}

fn escaped_field() -> Vec<u8> {
    let mut out = vec![0x0a];
    varint(&mut out, 350_000);
    out.resize(out.len().saturating_add(350_000), 0);
    out.extend_from_slice(&[0x12, 4, 0, 0, 0, 0, 0x18, 1]);
    search(wrapped(194, out))
}

fn search(query: Vec<u8>) -> Vec<u8> {
    let mut out = wrapped(258, wrapped(130, query));
    out.extend_from_slice(&[0x0a, 1, b'v']);
    out
}

fn request(components: usize) -> Vec<u8> {
    search(knn(components))
}

fn many_vectors(count: usize) -> Vec<u8> {
    let one = wrapped(42, knn(1));
    let mut boolean = Vec::with_capacity(one.len().checked_mul(count).expect("test size"));
    for _ in 0..count {
        boolean.extend_from_slice(&one);
    }
    search(wrapped(10, boolean))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "slow"]
async fn vector_admission_stays_within_the_existing_call_reservation() {
    let state = Arc::new(State::default());
    *state.search_answer.lock().expect("lock") = NO_HITS.into();
    let (server, budget, upstream) = start_with(&state, 64 << 20);
    let mut config = EdgeConfig::new(upstream, WORKERS);
    config.grpc = Some("127.0.0.1:0".parse().expect("addr"));
    config.grpc_max_message = LIMIT;
    let edge = Edge::start(config, &budget).expect("starts");
    let mut client = h2c(edge.grpc_addr().expect("addr")).await;
    // Warm the connection and schema before measuring only the vector request.
    assert_eq!(
        grpc_call(&mut client, SEARCH, &[], grpc_frame(0, &request(1)))
            .await
            .expect("reply")
            .grpc_status,
        Some(0)
    );
    state.searches.lock().expect("lock").clear();
    let component_bytes = 2 * std::mem::size_of::<prost_reflect::Value>()
        + 2 * std::mem::size_of::<serde_json::Value>()
        + 48;
    // Four messages, seven fields, and two one-byte strings in this canonical wire request.
    let structural_bytes = 4usize
        .saturating_mul(2048)
        .saturating_add(7usize.saturating_mul(256))
        .saturating_add(28);
    let wire_overhead = request(16_000)
        .len()
        .saturating_sub(16_000usize.saturating_mul(4));
    let admitted = LIMIT
        .saturating_mul(4)
        .saturating_sub(structural_bytes)
        .saturating_sub(wire_overhead)
        / component_bytes.saturating_add(4);
    for (components, expected) in [
        (16_000, 0),
        (admitted, 0),
        (admitted.saturating_add(1), 8),
        (262_000, 8),
        (10_000, 8),
        (0, 8),
    ] {
        let bytes = if components == 0 {
            escaped_field()
        } else if components == 10_000 {
            many_vectors(components)
        } else {
            request(components)
        };
        assert!(bytes.len() < LIMIT, "a framed message below the byte limit");
        let framed = grpc_frame(0, &bytes);
        let before = state.searches.lock().expect("lock").len();
        let window = PeakWindow::start(&ALLOC);
        let reply = grpc_call(&mut client, SEARCH, &[], framed)
            .await
            .expect("reply");
        let peak = window.peak_bytes();
        assert_eq!(
            reply.grpc_status,
            Some(expected),
            "{:?}",
            reply.grpc_message
        );
        let calls = state
            .searches
            .lock()
            .expect("lock")
            .len()
            .saturating_sub(before);
        assert_eq!(
            calls,
            usize::from(expected == 0),
            "only admitted vectors reach REST"
        );
        println!(
            "components={components} status={expected} peak={peak} reserved={}",
            LIMIT.saturating_mul(4)
        );
        assert!(
            peak <= LIMIT.saturating_mul(4),
            "vector representations exceeded the existing call reservation: {peak}"
        );
    }
    edge.shutdown();
    server.shutdown();
}
