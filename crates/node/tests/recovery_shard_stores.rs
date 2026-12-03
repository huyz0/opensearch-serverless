//! docs/specs/recovery-shard-stores: `_recovery` and `_shard_stores` answer
//! no recovery and no unassigned copy, and `_cat/fielddata` holds no row.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use cluster_support::{get, index, rig, sent};
use oss_blob::S3Op;

// docs/specs/recovery-shard-stores AC-1, AC-2
#[test]
fn recovery_and_shard_stores_answer_nothing_to_report() {
    let r = rig();
    index(&r, "logs", 2);
    for (path, want) in [
        ("/logs/_recovery", "{}"),
        ("/logs/_recovery?active_only=true&detailed=true", "{}"),
        ("/logs/_shard_stores", "{\"indices\":{}}"),
        ("/logs/_shard_stores?status=green", "{\"indices\":{}}"),
    ] {
        let (reply, read) = sent(&r, || get(&r, path));
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        assert_eq!(reply.text(), want, "{path}");
        assert_eq!(read, [(S3Op::Get, 1)], "{path}: the descriptor alone");
    }
    index(&r, "logs-2", 1);
    for (path, want) in [
        ("/_recovery", "{}"),
        ("/_shard_stores?status=green", "{\"indices\":{}}"),
        ("/logs*/_recovery", "{}"),
        ("/_all/_shard_stores", "{\"indices\":{}}"),
        ("/missing/_recovery?ignore_unavailable=true", "{}"),
    ] {
        let (reply, read) = sent(&r, || get(&r, path));
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        assert_eq!(reply.text(), want, "{path}");
        assert!(
            read.is_empty(),
            "{path}: a pattern is never expanded: {read:?}"
        );
    }
    for path in ["/missing/_recovery", "/missing/_shard_stores"] {
        let reply = get(&r, path);
        assert_eq!(reply.status, 404, "{path}: {}", reply.text());
        assert!(
            reply.text().contains("index_not_found_exception"),
            "{path}: {}",
            reply.text()
        );
    }
}

// docs/specs/recovery-shard-stores AC-3
#[test]
fn cat_fielddata_has_stock_columns_and_no_row() {
    let r = rig();
    let (reply, read) = sent(&r, || get(&r, "/_cat/fielddata?v"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        reply.text().split_whitespace().collect::<Vec<_>>(),
        ["id", "host", "ip", "node", "field", "size"]
    );
    assert!(read.is_empty(), "{read:?}");
    let aliased = get(&r, "/_cat/fielddata/title?v&h=n,f,s");
    assert_eq!(aliased.status, 200, "{}", aliased.text());
    assert_eq!(
        aliased.text().split_whitespace().collect::<Vec<_>>(),
        ["n", "f", "s"]
    );
}
