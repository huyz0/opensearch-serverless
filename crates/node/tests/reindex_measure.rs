//! A measurement, run by hand: `POST /_reindex` of a one-shard index through
//! one booted node over the S3 emulator with the Java shell's latency, at
//! `serverless.reindex.bulk_docs` 1 and 500; and of an eight-shard index at
//! `slices` 1, 2, 4 and 8. `REINDEX_DOCS` (3000; 24000 for the slices).
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: counts and durations of a measurement; an overflow panics the test.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]
#![allow(clippy::cast_precision_loss)]

mod suite_rig;

use std::time::{Duration, Instant};

use oss_blob::S3Op;
use suite_rig::{Cluster, wait_for};

#[test]
#[ignore = "a measurement, run by hand"]
fn reindex_at_one_document_a_bulk_and_at_five_hundred() {
    let docs: usize = std::env::var("REINDEX_DOCS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3_000);
    let mut cluster = Cluster::new(10_000, 1, false).expect("the emulator");
    cluster.add("n1");
    wait_for("the node sees itself", 60, || cluster.nodes_seen(0) == 1);
    for (n, bulk_docs) in [(0, 500), (1, 1)] {
        let (src, dst) = (format!("src{n}"), format!("dst{n}"));
        for name in [&src, &dst] {
            let r = cluster.call(0, "PUT", &format!("/{name}"), None);
            assert_eq!(r.status, 200, "{}", r.text());
        }
        for chunk in (0..docs).collect::<Vec<_>>().chunks(500) {
            let mut body = String::new();
            for id in chunk {
                body.push_str(&format!(
                    "{{\"index\":{{\"_index\":\"{src}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                    "x".repeat(200)
                ));
            }
            let since = Instant::now();
            loop {
                let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
                if r.text().contains("\"errors\":false") {
                    break;
                }
                assert!(since.elapsed() < Duration::from_secs(60), "{}", r.text());
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        cluster.put_setting("serverless.reindex.bulk_docs", &bulk_docs.to_string());
        std::thread::sleep(Duration::from_secs(12));
        let (puts0, began) = (cluster.sent(S3Op::Put), Instant::now());
        let body = format!(r#"{{"source":{{"index":"{src}"}},"dest":{{"index":"{dst}"}}}}"#);
        let r = cluster.call(0, "POST", "/_reindex?refresh=true", Some(&body));
        let took = began.elapsed().as_secs_f64();
        assert_eq!(r.status, 200, "{}", r.text());
        println!(
            "bulk_docs {bulk_docs}: {docs} docs in {took:.1} s = {:.0} docs/s, {} PUTs; {}",
            docs as f64 / took,
            cluster.sent(S3Op::Put) - puts0,
            r.text().chars().take(260).collect::<String>()
        );
    }
}

#[test]
#[ignore = "a measurement, run by hand"]
fn reindex_of_an_eight_shard_index_at_one_to_eight_slices() {
    let docs: usize = std::env::var("REINDEX_DOCS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(24_000);
    let mut cluster = Cluster::new(10_000, 1, false).expect("the emulator");
    cluster.add("n1");
    wait_for("the node sees itself", 60, || cluster.nodes_seen(0) == 1);
    let settings = r#"{"settings":{"index":{"number_of_shards":8}}}"#;
    let r = cluster.call(0, "PUT", "/src", Some(settings));
    assert_eq!(r.status, 200, "{}", r.text());
    for chunk in (0..docs).collect::<Vec<_>>().chunks(500) {
        let mut body = String::new();
        for id in chunk {
            body.push_str(&format!(
                "{{\"index\":{{\"_index\":\"src\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                "x".repeat(200)
            ));
        }
        let since = Instant::now();
        loop {
            let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
            if r.text().contains("\"errors\":false") {
                break;
            }
            assert!(since.elapsed() < Duration::from_secs(60), "{}", r.text());
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    std::thread::sleep(Duration::from_secs(12));
    for slices in [1, 2, 4, 8, 1] {
        let dst = format!("dst{slices}x{}", cluster.sent(S3Op::Put));
        let r = cluster.call(0, "PUT", &format!("/{dst}"), Some(settings));
        assert_eq!(r.status, 200, "{}", r.text());
        let (puts0, gets0, began) = (
            cluster.sent(S3Op::Put),
            cluster.sent(S3Op::Get),
            Instant::now(),
        );
        let body = format!(r#"{{"source":{{"index":"src"}},"dest":{{"index":"{dst}"}}}}"#);
        let r = cluster.call(
            0,
            "POST",
            &format!("/_reindex?refresh=true&slices={slices}"),
            Some(&body),
        );
        let took = began.elapsed().as_secs_f64();
        assert_eq!(r.status, 200, "{}", r.text());
        println!(
            "slices {slices}: {docs} docs in {took:.1} s = {:.0} docs/s, {} PUTs, {} GETs; {}",
            docs as f64 / took,
            cluster.sent(S3Op::Put) - puts0,
            cluster.sent(S3Op::Get) - gets0,
            r.text().chars().take(200).collect::<String>()
        );
    }
}
