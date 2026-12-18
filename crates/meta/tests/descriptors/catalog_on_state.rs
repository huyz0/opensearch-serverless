//! docs/specs/metadata-on-state/SPEC.md AC-3 and AC-4: the catalog (names,
//! descriptors, aliases, tombstones and their markers, the sweep, listings,
//! change stripes, the cluster config) goes through the state store. On an
//! in-memory state store the same script gives the same answers, no request
//! reaches the object store, and each state operation stands for exactly
//! one request the object store's registers make.

use std::sync::Arc;

use oss_blob::state::{MemState, MeteredState, StateCounts, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{AliasRecord, IndexRecord};
use oss_meta::{
    BUCKET_MILLIS, ChangeStripes, ClusterConfig, DeleteMode, DescriptorStore, Sweep, Target,
};

use crate::{BASE, counted};

/// 2025-11-15T00:00Z.
const T0: i64 = 1_763_164_800_000;

/// What the script saw, to compare across stores.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    lines: Vec<String>,
}

/// One catalog over `blob`, its registers in `state` when given.
fn catalog(
    blob: &Arc<dyn BlobStore>,
    state: Option<&Arc<dyn StateStore>>,
) -> (DescriptorStore, ClusterConfig) {
    let mut stripes = ChangeStripes::new(Arc::clone(blob), BASE).unwrap();
    let mut d = DescriptorStore::new(Arc::clone(blob), BASE, DeleteMode::Tombstone).unwrap();
    let mut c = ClusterConfig::new(Arc::clone(blob), BASE).unwrap();
    if let Some(state) = state {
        stripes = stripes.with_state(Arc::clone(state));
        d = d.with_state(Arc::clone(state));
        c = c.with_state(Arc::clone(state));
    }
    (d.record_changes_in(stripes), c)
}

/// Creates, updates, aliases, lists, deletes, sweeps and sets a setting,
/// writing down every answer.
fn script(d: &DescriptorStore, c: &ClusterConfig) -> Seen {
    let mut lines = Vec::new();
    let mut buf = vec![0u8; 8192];
    let g = d
        .create(&IndexRecord::new("logs-1", "u1", 1), T0, &mut buf)
        .unwrap();
    d.create(&IndexRecord::new("logs-2", "u2", 2), T0, &mut buf)
        .unwrap();
    d.create(&IndexRecord::new("other", "u3", 1), T0, &mut buf)
        .unwrap();
    let moved = d
        .update(&IndexRecord::new("logs-1", "u1", 3), g, &mut buf)
        .unwrap();
    lines.push(format!("update applied {}", moved.is_some()));
    lines.push(format!(
        "stale update applied {}",
        d.update(&IndexRecord::new("logs-1", "u1", 4), g, &mut buf)
            .unwrap()
            .is_some()
    ));
    let alias = d
        .create_alias(&AliasRecord::new("logs", &["logs-1"]), T0, &mut buf)
        .unwrap();
    lines.push(format!("alias created {}", alias != 0));
    lines.push(format!(
        "second create refused {:?}",
        d.create(&IndexRecord::new("logs-1", "u9", 1), T0, &mut buf)
            .err()
    ));
    match d.resolve("logs", &mut buf).unwrap().target {
        Target::Alias(a) => lines.push(format!("alias resolves to {:?}", a.indices)),
        other => lines.push(format!("alias resolved to {other:?}")),
    }
    let mut listed = Vec::new();
    d.list_page("logs-", None, 10, &mut buf, &mut |r| {
        listed.push(format!("{} {}", r.name, r.number_of_shards));
    })
    .unwrap();
    lines.push(format!("listed {listed:?}"));
    lines.push(format!("names {:?}", d.names_with_prefix("", 10).unwrap()));
    let g2 = d.resolve("logs-2", &mut buf).unwrap().generation;
    lines.push(format!(
        "tombstoned {}",
        d.delete_if_unchanged("logs-2", g2, T0).unwrap()
    ));
    lines.push(format!(
        "gone {}",
        d.get("logs-2", &mut buf).unwrap().is_none()
    ));
    let later = T0 + 7 * BUCKET_MILLIS;
    let clock = || later;
    let mut removed = Vec::new();
    let swept = d
        .sweep_tombstones(
            &Sweep {
                now_millis: later,
                quarantine_millis: 6 * BUCKET_MILLIS,
                page: 10,
                owns_bucket: &|_| true,
                clock: &clock,
            },
            &mut buf,
            &mut |name| removed.push(name.to_owned()),
        )
        .unwrap();
    lines.push(format!("swept {swept:?} {removed:?}"));
    d.create(&IndexRecord::new("logs-2", "u4", 1), later, &mut buf)
        .unwrap();
    lines.push(format!(
        "recreated uuid {:?}",
        d.get("logs-2", &mut buf)
            .unwrap()
            .map(|r| r.uuid.into_owned())
    ));
    d.delete("other").unwrap();
    lines.push(format!(
        "deleted {}",
        d.get("other", &mut buf).unwrap().is_none()
    ));
    c.update(&[("cluster.x", Some("1"))], &mut buf).unwrap();
    lines.push(format!("setting {:?}", c.read(&mut buf).unwrap().settings));
    Seen { lines }
}

fn requests(sent: &[(S3Op, u64)]) -> u64 {
    sent.iter().map(|(_, n)| n).sum()
}

#[test]
fn the_catalog_on_a_state_store_answers_as_on_the_bucket_with_no_request_to_it() {
    let bucket: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
    let (d, c) = catalog(&bucket, None);
    let (on_bucket, bucket_sent) = counted(bucket.meter(), || script(&d, &c));

    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
    let counts = Arc::new(StateCounts::new("memory"));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(
        Arc::new(MemState::new(64 << 20)),
        Arc::clone(&counts),
    ));
    let (d, c) = catalog(&blob, Some(&state));
    let (on_state, blob_sent) = counted(blob.meter(), || script(&d, &c));

    assert_eq!(on_state, on_bucket);
    assert!(blob_sent.is_empty(), "{blob_sent:?}");
    // One state operation for each request the bucket's registers made:
    // the seam adds and drops nothing.
    assert_eq!(counts.total(), requests(&bucket_sent), "{bucket_sent:?}");
    assert!(counts.total() > 20);
}
