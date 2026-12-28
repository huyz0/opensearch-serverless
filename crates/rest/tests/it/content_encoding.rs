//! Compressed request bodies, read through a real server.

// ARITH: small fixed sizes in a test; no overflow.
#![allow(clippy::arithmetic_side_effects)]

use crate::support;

use std::io::Write;

use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use oss_rest::{JSON, Method, Request, Response, RestError, Router, ServerConfig};
use serde_json::json;
use support::{Client, small, start};

/// Reads the body to its end and reports its size and whether it was sized up front.
fn count(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let declared = req.body().declared_length();
    let mut bytes = 0usize;
    let mut sum = 0u64;
    while let Some(c) = req.body().next_chunk()? {
        bytes = bytes.saturating_add(c.len());
        sum = c
            .iter()
            .fold(sum, |a, &b| a.wrapping_mul(31).wrapping_add(u64::from(b)));
    }
    resp.send(
        200,
        JSON,
        json!({"bytes": bytes, "declared": declared, "sum": sum})
            .to_string()
            .as_bytes(),
    )
}

fn router() -> Router {
    Router::new()
        .route(Method::Post, "/_count", &[], count)
        .expect("routes")
}

fn payload(n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| b'a' + ((i * 7 + i / 13) % 26) as u8)
        .collect()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = GzEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).expect("writes");
    e.finish().expect("finishes")
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).expect("writes");
    e.finish().expect("finishes")
}

fn request(encoding: &str, body: &[u8]) -> Vec<u8> {
    let mut raw = format!(
        "POST /_count HTTP/1.1\r\nContent-Type: application/json\r\nContent-Encoding: {encoding}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

fn sum_of(data: &[u8]) -> u64 {
    data.iter()
        .fold(0u64, |a, &b| a.wrapping_mul(31).wrapping_add(u64::from(b)))
}

#[test]
fn gzip_and_deflate_bodies_read_back_as_sent() {
    let server = start(small(), router());
    // Larger than a body buffer (4096) both ways, so it takes several chunks.
    let data = payload(50_000);
    for (name, body) in [
        ("gzip", gzip(&data)),
        ("deflate", zlib(&data)),
        ("GZIP", gzip(&data)),
    ] {
        let mut c = Client::connect(server.local_addr());
        let r = c.request(&request(name, &body));
        assert_eq!(r.status, 200, "{name}");
        assert_eq!(r.json()["bytes"], 50_000, "{name}");
        assert_eq!(r.json()["sum"], sum_of(&data), "{name}");
        assert_eq!(
            r.json()["declared"],
            serde_json::Value::Null,
            "{name}: inflated size is unknown"
        );
    }
    // Identity is a no-op and keeps its declared length.
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request("identity", b"hello"));
    assert_eq!(
        (r.json()["bytes"].as_u64(), r.json()["declared"].as_u64()),
        (Some(5), Some(5))
    );
    server.shutdown();
}

#[test]
fn a_chunked_gzip_body_reads_too() {
    let server = start(small(), router());
    let data = payload(20_000);
    let body = gzip(&data);
    let mut c = Client::connect(server.local_addr());
    c.send(b"POST /_count HTTP/1.1\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n").expect("head");
    for piece in body.chunks(1000) {
        c.send(format!("{:x}\r\n", piece.len()).as_bytes())
            .expect("size");
        c.send(piece).expect("data");
        c.send(b"\r\n").expect("end");
    }
    c.send(b"0\r\n\r\n").expect("last");
    let r = c.reply().expect("reply");
    assert_eq!(r.json()["bytes"], 20_000);
    assert_eq!(r.json()["sum"], sum_of(&data));
    server.shutdown();
}

#[test]
fn an_inflated_body_is_bounded_by_the_content_length_limit() {
    let config = ServerConfig {
        max_content_length: 10_000,
        ..small()
    };
    let server = start(config, router());
    // Compresses to a few dozen bytes, so the compressed length passes.
    for (n, status) in [(10_000usize, 200u16), (10_001, 413)] {
        let body = gzip(&vec![b'a'; n]);
        assert!(body.len() < 200);
        let mut c = Client::connect(server.local_addr());
        let r = c.request(&request("gzip", &body));
        assert_eq!(r.status, status, "{n} inflated bytes");
    }
    server.shutdown();
}

#[test]
fn a_corrupt_or_cut_short_body_is_400_and_closes() {
    let server = start(small(), router());
    let data = payload(5_000);
    let good = gzip(&data);
    let mut bad_crc = good.clone();
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 0xff;
    let mut bad_len = good.clone();
    bad_len[n - 1] ^= 0x01;
    let mut trailing = good.clone();
    trailing.extend_from_slice(b"junk");
    let mut not_gzip = good.clone();
    not_gzip[0] = 0;
    let cut = good[..good.len() - 10].to_vec();
    let mut garbled = zlib(&data);
    let mid = garbled.len() / 2;
    garbled[mid] ^= 0xff;
    for (name, body) in [
        ("gzip", bad_crc),
        ("gzip", bad_len),
        ("gzip", trailing),
        ("gzip", not_gzip),
        ("gzip", cut),
        ("deflate", garbled),
    ] {
        let mut c = Client::connect(server.local_addr());
        let r = c.request(&request(name, &body));
        assert_eq!(r.status, 400, "{name}");
        assert!(c.is_closed());
    }
    server.shutdown();
}

#[test]
fn a_gzip_header_with_optional_fields_reads() {
    let server = start(small(), router());
    let data = payload(9_000);
    let mut e = flate2::GzBuilder::new()
        .filename("name.json")
        .comment("a comment")
        .extra(vec![1u8, 2, 3, 4, 5])
        .write(Vec::new(), Compression::fast());
    e.write_all(&data).expect("writes");
    let body = e.finish().expect("finishes");
    let mut c = Client::connect(server.local_addr());
    let r = c.request(&request("gzip", &body));
    assert_eq!(r.json()["sum"], sum_of(&data));
    server.shutdown();
}

#[test]
fn other_codings_are_415() {
    let server = start(small(), router());
    for raw in [
        request("br", b"x"),
        request("gzip, br", b"x"),
        b"POST /_count HTTP/1.1\r\nContent-Encoding: gzip\r\nContent-Encoding: gzip\r\nContent-Length: 1\r\n\r\nx".to_vec(),
    ] {
        let mut c = Client::connect(server.local_addr());
        let r = c.request(&raw);
        assert_eq!(r.status, 415, "{:?}", String::from_utf8_lossy(&raw));
    }
    server.shutdown();
}
