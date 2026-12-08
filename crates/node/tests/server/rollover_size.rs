//! docs/specs/rollover-size: `max_size` and `max_primary_shard_size` compare the committed
//! bytes of the shards, read from each shard's commit manifest.

// ARITH: request counts subtracted from later ones; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use crate::rollover_route::{Rig, call, json, rig};

use oss_blob::{BlobStore, S3Op};
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_testkit::budget;

/// An alias `app` over `app-000001` of two shards, whose shards' commits hold `sizes` bytes.
fn two_shards(r: &Rig, sizes: [u64; 2]) {
    let made = call(
        r,
        "PUT",
        "/app-000001",
        Some(r#"{"settings":{"index":{"number_of_shards":2}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let alias = call(
        r,
        "PUT",
        "/app-000001/_alias/app",
        Some(r#"{"is_write_index":true}"#),
    );
    assert_eq!(alias.status, 200, "{}", alias.text());
    let store = DescriptorStore::new(
        std::sync::Arc::clone(&r.store) as std::sync::Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("names");
    let mut buf = vec![0u8; 1 << 16];
    let uuid = store
        .get("app-000001", &mut buf)
        .expect("reads")
        .expect("exists")
        .uuid
        .to_string();
    for (shard, length) in sizes.into_iter().enumerate() {
        let at = ShardRef {
            index: "app-000001",
            uuid: &uuid,
            shard: u32::try_from(shard).expect("few"),
        };
        let entries = [ManifestEntry {
            name: "_0.si",
            location: FileLocation::Whole { term_dir: "t=1" }.encode(),
            length,
        }];
        let value = encode_manifest(1, Some("n1"), &entries, -1, -1).expect("encodes");
        r.store
            .create_register(&at.manifest_key("").expect("key"), &value)
            .expect("published");
    }
}

/// How many indices the alias `app` holds.
fn members(r: &Rig) -> usize {
    json(&call(r, "GET", "/_alias/app", None))
        .as_object()
        .expect("object")
        .len()
}

fn dry(r: &Rig, conditions: &str) -> serde_json::Value {
    let body = format!(r#"{{"conditions":{conditions}}}"#);
    let reply = call(r, "POST", "/app/_rollover?dry_run=true", Some(&body));
    assert_eq!(reply.status, 200, "{}", reply.text());
    json(&reply)
}

// AC-1, AC-2, AC-3
#[test]
fn a_size_condition_compares_the_committed_bytes_and_costs_a_read_a_shard() {
    let r = rig();
    two_shards(&r, [600, 500]);
    // The sum is 1,100 and the largest shard 600.
    let met = |c: &str| dry(&r, c)["conditions"].clone();
    assert_eq!(met(r#"{"max_size":"1100b"}"#)["[max_size: 1kb]"], true);
    assert_eq!(met(r#"{"max_size":"1101b"}"#)["[max_size: 1kb]"], false);
    assert_eq!(
        met(r#"{"max_primary_shard_size":"600b"}"#)["[max_primary_shard_size: 600b]"],
        true
    );
    assert_eq!(
        met(r#"{"max_primary_shard_size":"601b"}"#)["[max_primary_shard_size: 601b]"],
        false
    );
    // Two conditions read each shard once: one register GET a shard, no LIST.
    let gets = |r: &Rig| r.store.meter().count(S3Op::Get);
    let lists = r.store.meter().count(S3Op::List);
    let before = gets(&r);
    dry(&r, r#"{"max_size":"1b","max_primary_shard_size":"1b"}"#);
    let spent = gets(&r) - before;
    let all = |r: &Rig| {
        [S3Op::Get, S3Op::Put, S3Op::Delete, S3Op::Head, S3Op::List]
            .into_iter()
            .map(|op| r.store.meter().count(op))
            .sum::<u64>()
    };
    let at = all(&r);
    dry(&r, r#"{"max_size":"1b","max_primary_shard_size":"1b"}"#);
    budget::check(
        "rollover.size.requests",
        all(&r) - at,
        "a dry-run rollover of an alias whose index has two shards, with both size conditions",
    );
    let one_condition_before = gets(&r);
    dry(&r, r#"{"max_size":"1b"}"#);
    assert_eq!(gets(&r) - one_condition_before, spent, "once for both");
    assert_eq!(r.store.meter().count(S3Op::List), lists, "no LIST");
    // It rolls on a met size and not on an unmet one.
    let no = call(
        &r,
        "POST",
        "/app/_rollover",
        Some(r#"{"conditions":{"max_size":"2kb"}}"#),
    );
    assert_eq!(json(&no)["rolled_over"], false);
    assert_eq!(members(&r), 1);
    let yes = call(
        &r,
        "POST",
        "/app/_rollover",
        Some(r#"{"conditions":{"max_size":"1000b"}}"#),
    );
    assert_eq!(json(&yes)["rolled_over"], true, "{}", yes.text());
}

// AC-4
#[test]
fn a_shard_with_no_commit_refuses_instead_of_counting_short() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/app-000001", None).status, 200);
    let alias = call(
        &r,
        "PUT",
        "/app-000001/_alias/app",
        Some(r#"{"is_write_index":true}"#),
    );
    assert_eq!(alias.status, 200);
    let reply = call(
        &r,
        "POST",
        "/app/_rollover",
        Some(r#"{"conditions":{"max_size":"1b"}}"#),
    );
    assert_eq!(reply.status, 501, "{}", reply.text());
    assert!(
        reply.text().contains("published no commit"),
        "{}",
        reply.text()
    );
    assert_eq!(members(&r), 1);
}
