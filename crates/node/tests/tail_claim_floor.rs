//! One reader request never forgets a writer claim while reopening its shard.

#![cfg(all(feature = "reader", feature = "writer"))]

#[path = "overlay_search_rig/mod.rs"]
mod rig;
mod support;

use lucene_store::{DataOutput, Directory};
use oss_blob::BlobStore;
use oss_format::{CommitManifest, ManifestEntry};
use oss_node::overlay_builder::TailFetcher;
use oss_node::tail_fresh::TailFresh;
use oss_node::tail_held::TailHeld;
use oss_transport::actions::tail::{FetchRequest, FetchResponse, NONE};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

struct FirstClaim(AtomicU64);
impl TailFetcher for FirstClaim {
    fn fetch(&self, _: &str, _: &FetchRequest) -> Option<FetchResponse> {
        (self.0.fetch_add(1, Ordering::Relaxed) == 0).then_some(FetchResponse {
            records: Vec::new(),
            subscription: NONE,
            complete: false,
            claimed_through: 11,
        })
    }
}

fn manifest(bytes: &[u8], writer: Option<&str>, stage: i64) -> Vec<u8> {
    let parsed = CommitManifest::parse(bytes).unwrap();
    let files: Vec<_> = parsed
        .files()
        .iter()
        .map(|f| ManifestEntry {
            name: f.name.as_ref(),
            location: f.location.encode(),
            length: f.length.unwrap(),
        })
        .collect();
    oss_format::encode_manifest_with_docs(
        parsed.term,
        writer,
        &files,
        parsed.wal_ordinal,
        stage,
        parsed.digest.as_ref(),
        u64::try_from(parsed.docs).ok(),
    )
    .unwrap()
}

// Native segment diagnostics contain the host kernel release and wall-clock
// timestamp. Fix these before publishing, so the real stored/read bytes have
// the same exact budgets on local and hosted Linux runners.
fn publish(writing: &mut rig::Writing<'_>, ids: &[&str]) -> Vec<u8> {
    let docs: Vec<_> = ids.iter().map(|id| (*id, r#"{"n":1}"#)).collect();
    let published = writing.publish_docs_with(&docs, |dir| {
        for segment in lucene_index::segment_infos::read_latest(dir)
            .unwrap()
            .segments
        {
            let name = format!("{}.si", segment.segment_name);
            let original = dir.open(&name).unwrap();
            let mut info =
                lucene_index::segment_info::parse_for_commit(&original, &segment).unwrap();
            println!(
                "CLAIM_FLOOR original {name} diagnostics={:?}",
                info.diagnostics
            );
            for (key, value) in &mut info.diagnostics {
                let fixed = match key.as_str() {
                    "os" => "Linux",
                    "os.arch" => "amd64",
                    "os.version" => "6.18.64",
                    "timestamp" => "1700000000000",
                    _ => continue,
                };
                *value = fixed.to_owned();
            }
            let fixed = lucene_index::segment_info::write(&info, "");
            println!(
                "CLAIM_FLOOR canonical {name} original_bytes={} canonical_bytes={}",
                original.len(),
                fixed.len()
            );
            // Native re-encoding preserves the format and recomputes checksum.
            let parsed = lucene_index::segment_info::parse_for_commit(&fixed, &segment).unwrap();
            assert_eq!(parsed.doc_count, info.doc_count);
            assert_eq!(parsed.files, info.files);
            if fixed.as_slice() == original.as_ref() {
                continue;
            }
            dir.delete_file(&name).unwrap();
            let mut output = dir.create_output(&name).unwrap();
            output.write_bytes(&fixed);
            output.close().unwrap();
        }
    });
    let parsed = CommitManifest::parse(&published).unwrap();
    let layout: Vec<_> = parsed
        .files()
        .iter()
        .map(|file| (file.name.as_ref(), file.length, file.location.range()))
        .collect();
    println!(
        "CLAIM_FLOOR manifest_bytes={} layout={layout:?}",
        published.len()
    );
    published
}

#[test]
fn rest_count_and_search_retain_claims_after_unanswered_fetches() {
    for route in ["/logs/_count", "/logs/_search"] {
        for warm in [false, true] {
            let root = oss_testkit::TempDir::new("claim-floor-http");
            let dir = lucene_store::ByteBuffersDirectory::new();
            let fx = rig::fixture_with(
                root.path(),
                &dir,
                (rig::DESCRIPTOR, rig::MAPPING),
                "reader-1",
                |w| {
                    publish(w, &["a", "b"]);
                },
            );
            if warm {
                assert_eq!(fx.search().status, 200);
            }
            let fetch = Arc::new(FirstClaim(AtomicU64::new(0)));
            let held = Arc::new(TailHeld::new());
            held.track("u1", 0, 1);
            assert!(fx.service.set_tail_fresh(Arc::new(TailFresh::new(
                held,
                fetch.clone(),
                "reader-1".into(),
                Arc::new(|| 1000),
                true
            ))));
            let before = rig::counts(&fx.store);
            let bytes = fx.store.store().meter().bytes_read();
            let reply = support::request(fx.server.local_addr(), "POST", route, None);
            assert_eq!(reply.status, 503, "{route} warm={warm}: {}", reply.text());
            assert!(reply.text().contains("shard_behind_exception"));
            assert_eq!(fetch.0.load(Ordering::Relaxed), 4);
            let keys = if warm {
                (
                    "tail.claim_floor.warm.requests",
                    "tail.claim_floor.warm.bytes",
                )
            } else {
                (
                    "tail.claim_floor.cold.requests",
                    "tail.claim_floor.cold.bytes",
                )
            };
            measured(&fx, before, bytes, route, (warm, false, false), keys);
        }
    }
}

#[test]
fn rest_writerless_reopens_refuse_stale_commits_and_accept_covering_commits() {
    for route in ["/logs/_count", "/logs/_search"] {
        for warm in [false, true] {
            for covers in [false, true] {
                let root = oss_testkit::TempDir::new("claim-floor-writerless");
                let dir = lucene_store::ByteBuffersDirectory::new();
                let mut first = Vec::new();
                let mut fx = rig::fixture_with(
                    root.path(),
                    &dir,
                    (rig::DESCRIPTOR, rig::MAPPING),
                    "reader-1",
                    |w| {
                        first = publish(w, &["a", "b"]);
                    },
                );
                if warm {
                    assert_eq!(fx.search().status, 200);
                }
                let current = if covers {
                    publish(
                        &mut fx.writing,
                        &["c", "d", "e", "f", "g", "h", "i", "j", "k", "l"],
                    )
                } else {
                    first.clone()
                };
                // A writer-named pushed commit is consumed by the first open.
                // Subsequent opens see the valid writer-less register instead.
                let key = oss_format::ShardRef {
                    index: "logs",
                    uuid: "u1",
                    shard: 0,
                }
                .manifest_key("")
                .unwrap();
                let mut buffer = vec![0; 64 << 10];
                let found = fx
                    .store
                    .store()
                    .read_register(&key, &mut buffer)
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    fx.store
                        .store()
                        .swap_register(&key, found.generation, &manifest(&current, None, 101))
                        .unwrap(),
                    oss_blob::SwapOutcome::Applied(_)
                ));
                fx.service
                    .take_own("logs", "u1", 0, &manifest(&first, Some("node-1"), 100));
                let fetch = Arc::new(FirstClaim(AtomicU64::new(0)));
                let held = Arc::new(TailHeld::new());
                held.track("u1", 0, 1);
                assert!(fx.service.set_tail_fresh(Arc::new(TailFresh::new(
                    held,
                    fetch.clone(),
                    "reader-1".into(),
                    Arc::new(|| 1000),
                    true
                ))));
                let before = rig::counts(&fx.store);
                let bytes = fx.store.store().meter().bytes_read();
                let reply = support::request(fx.server.local_addr(), "POST", route, None);
                assert_eq!(
                    reply.status,
                    if covers { 200 } else { 503 },
                    "{route} warm={warm} covers={covers}: {}",
                    reply.text()
                );
                if covers {
                    let value: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
                    let count = if route.ends_with("_count") {
                        value["count"].as_u64()
                    } else {
                        value["hits"]["total"]["value"].as_u64()
                    };
                    assert_eq!(count, Some(12));
                } else {
                    assert!(reply.text().contains("shard_behind_exception"));
                }
                assert_eq!(fetch.0.load(Ordering::Relaxed), 1);
                let keys = match (covers, warm) {
                    (false, false) => (
                        "tail.claim_floor.writerless_cold.requests",
                        "tail.claim_floor.writerless_cold.bytes",
                    ),
                    (false, true) => (
                        "tail.claim_floor.writerless_warm.requests",
                        "tail.claim_floor.writerless_warm.bytes",
                    ),
                    (true, false) => (
                        "tail.claim_floor.covering_cold.requests",
                        "tail.claim_floor.covering_cold.bytes",
                    ),
                    (true, true) => (
                        "tail.claim_floor.covering_warm.requests",
                        "tail.claim_floor.covering_warm.bytes",
                    ),
                };
                measured(&fx, before, bytes, route, (warm, true, covers), keys);
            }
        }
    }
}

fn measured(
    fx: &rig::Fixture<'_>,
    before: [u64; 7],
    bytes: u64,
    route: &str,
    (warm, writerless, covers): (bool, bool, bool),
    keys: (&str, &str),
) {
    let after = rig::counts(&fx.store);
    let delta: [u64; 7] = std::array::from_fn(|i| after[i].saturating_sub(before[i]));
    let read = fx.store.store().meter().bytes_read().saturating_sub(bytes);
    let (expected, expected_bytes, label) = match (writerless, covers, warm) {
        (false, false, false) => ([8, 4, 0, 0, 0, 0, 0], 16996, "cold"),
        (false, false, true) => ([6, 3, 0, 0, 0, 0, 0], 12747, "warm"),
        (true, false, false) => ([7, 4, 0, 0, 0, 0, 0], 16000, "writerless_cold"),
        (true, false, true) => ([6, 3, 0, 0, 0, 0, 0], 12741, "writerless_warm"),
        (true, true, false) => ([3, 3, 0, 0, 0, 0, 0], 11740, "covering_cold"),
        (true, true, true) => ([2, 2, 0, 0, 0, 0, 0], 8481, "covering_warm"),
        _ => unreachable!("no ordinary covering case in this fixture"),
    };
    for (op, (actual, expected)) in oss_blob::S3Op::ALL
        .into_iter()
        .zip(delta.into_iter().zip(expected))
    {
        assert_eq!(actual, expected, "{route} {label} {op:?}");
    }
    println!("CLAIM_FLOOR observed {route} {label} ops={delta:?} bytes={read}");
    assert_eq!(read, expected_bytes, "{route} {label} bytes");
    oss_testkit::budget::check(keys.0, delta.into_iter().sum(), route);
    oss_testkit::budget::check(keys.1, read, route);
    println!(
        "CLAIM_FLOOR {route} warm={warm} writerless={writerless} covers={covers} ops={delta:?} bytes={read}"
    );
}
