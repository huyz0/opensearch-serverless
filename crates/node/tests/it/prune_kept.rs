//! docs/specs/search-shard-pruning AC-14 to AC-16: what pruning reads for a
//! skipped shard is kept, so a later search judges it again with fewer
//! requests, never past what the kept reads can prove.

use oss_blob::{BlobStore, SliceSource};
use oss_node::search::prune::{PRUNE_ENABLED, PRUNE_KEEP_MILLIS};

use crate::prune::{Head, IN, Node, OUT, QUIET, Store, node, put_head, shards};
use crate::support::put_variant;

/// A pruning node keeping a quiet head and a descriptor `keep` ms.
fn keeping(keep: u32) -> Node {
    let on = node(false, |_| QUIET);
    on.set(
        2,
        &[
            (PRUNE_ENABLED.key(), "true"),
            (PRUNE_KEEP_MILLIS.key(), &keep.to_string()),
        ],
    );
    on
}

/// Rewrites shard `shard`'s commit at the same term with `year` up to 2020:
/// a commit published at the term a search already saw quiet.
fn widen(store: &Store, shard: u32) {
    let key = format!("segments/compat-range#compat-range-uuid#{shard}/manifest");
    let mut buf = vec![0u8; 1 << 16];
    let read = store
        .store()
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("a manifest");
    let text = String::from_utf8_lossy(&buf[8..read.len]).into_owned();
    assert!(text.contains(r#""max":2010"#), "{text}");
    let mut out = buf[..8].to_vec();
    out.extend_from_slice(text.replace(r#""max":2010"#, r#""max":2020"#).as_bytes());
    store.put(&key, &mut SliceSource::new(&out)).expect("puts");
}

#[test]
fn a_skipped_shard_is_judged_again_from_what_was_kept() {
    let on = keeping(60_000);
    let (first, _) = on.search(OUT);
    assert!(shards(&first).contains(r#""skipped":2"#), "{first}");
    // The registers are read once more, after the heads were seen quiet.
    let (second, requests) = on.search(OUT);
    assert!(shards(&second).contains(r#""skipped":2"#), "{second}");
    assert_eq!(requests, 2, "{}", on.store.store().detail());
    let (third, requests) = on.search(OUT);
    assert!(shards(&third).contains(r#""skipped":2"#), "{third}");
    assert_eq!(requests, 0, "{}", on.store.store().detail());
}

#[test]
fn with_nothing_kept_a_search_reads_the_descriptor_and_heads_again() {
    let on = keeping(0);
    on.search(OUT);
    let (_, requests) = on.search(OUT);
    // The descriptor, and each skipped shard's register and head.
    assert_eq!(requests, 5, "{}", on.store.store().detail());
    let (body, requests) = on.search(OUT);
    // Verified: the descriptor and the heads.
    assert!(shards(&body).contains(r#""skipped":2"#), "{body}");
    assert_eq!(requests, 3, "{}", on.store.store().detail());
}

#[test]
fn a_commit_published_before_its_head_was_seen_quiet_is_read_again() {
    let on = keeping(60_000);
    on.search(OUT);
    // As if shard 1 published and was released between the first search's
    // register and head reads: the kept digest is not yet proven.
    widen(&on.store, 1);
    let (body, _) = on.search(OUT);
    assert!(shards(&body).contains(r#""skipped":1"#), "{body}");
}

#[test]
fn a_changed_descriptor_drops_what_was_kept_for_its_shards() {
    let on = keeping(0);
    on.search(OUT);
    on.search(OUT);
    put_variant(&on.store, "compat-range", "range3", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
            .replacen('{', r#"{"changed":1,"#, 1)
    });
    let (_, requests) = on.search(OUT);
    // Not 3: the registers are read again under the new descriptor.
    assert_eq!(requests, 5, "{}", on.store.store().detail());
}

#[test]
fn a_verified_shard_whose_head_was_taken_since_is_searched() {
    let on = keeping(0);
    on.search(OUT);
    on.search(OUT);
    let taken = Head {
        owner: Some("node-9"),
        term: 2,
        ..QUIET
    };
    put_head(&on.store, 1, &taken);
    let (body, _) = on.search(OUT);
    assert!(shards(&body).contains(r#""skipped":1"#), "{body}");
}

#[test]
fn a_kept_descriptor_judges_but_a_shard_opened_reads_it_again() {
    let on = keeping(60_000);
    on.search(OUT);
    // Restored under the same name inside the keep: a new uuid, whose
    // shards hold no commit.
    put_variant(&on.store, "compat-range", "range3", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":3"#)
            .replace("compat-range-uuid", "compat-range-restored")
    });
    let (body, _) = on.search(IN);
    // Shards 1 and 2 open under the new descriptor and find no commit; on
    // the kept one they would open the old uuid's, each with a hit.
    assert!(body.contains(r#""total":{"value":1,"#), "{body}");
}
