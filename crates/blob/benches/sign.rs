//! Wall-clock bench of signing one S3 request. Run with
//! `cargo bench -p oss-blob --bench sign`.

// ARITH: a bench's loop counters are small constants it chose itself.
#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;
use std::time::Instant;

use oss_blob::s3::sigv4::{self, Credentials, Scope, UNSIGNED_PAYLOAD};

fn main() {
    let creds = Credentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY");
    let scope = Scope {
        date: "20261201",
        region: "us-east-1",
        service: "s3",
    };
    let headers = [
        ("host", "bucket.s3.amazonaws.com"),
        ("x-amz-content-sha256", UNSIGNED_PAYLOAD),
        ("x-amz-date", "20261201T000000Z"),
    ];
    let query = sigv4::canonical_query(&[]);
    let canonical = sigv4::canonical_request(
        "PUT",
        "/tenant/index/shard/segments/_0.blob",
        &query,
        &headers,
        UNSIGNED_PAYLOAD,
    );
    let n = 200_000;
    let t = Instant::now();
    for _ in 0..n {
        black_box(sigv4::authorization(
            &creds,
            &scope,
            "20261201T000000Z",
            &canonical,
        ));
    }
    println!(
        "sign (authorization): {:.0} ns/request",
        t.elapsed().as_nanos() as f64 / n as f64
    );
}
