//! The versions a datasource leaves behind: kept for a grace, then deleted by
//! their derived keys, with no LIST.

#![cfg(feature = "coordinator")]
// ARITH: test sizes are small and fixed.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::ip2geo::TableStore;

const GRACE: u64 = 10 * 60 * 1000;
const FAR: u64 = u64::MAX / 2;

fn csv(blocks: u32, tag: &str) -> String {
    let filler = "x".repeat(90);
    let mut out = String::from("cidr,city,filler\n");
    for i in 0..blocks {
        let a = i * 256;
        out.push_str(&format!(
            "{}.{}.{}.0/24,{tag}-{i},{filler}\n",
            a >> 24,
            (a >> 16) & 255,
            (a >> 8) & 255
        ));
    }
    out
}

fn rig() -> (Arc<Emulator>, TableStore, Arc<dyn BlobStore>) {
    let emulator = Arc::new(Emulator::new(64 << 20, 1));
    let store: Arc<dyn BlobStore> = emulator.clone();
    let tables = TableStore::new(&store, "").unwrap();
    (emulator, tables, store)
}

fn publish(tables: &TableStore, version: &str, text: &str) {
    tables
        .publish("geo", version, text.as_bytes(), text.as_bytes())
        .expect("publish");
}

fn exists(store: &Arc<dyn BlobStore>, version: &str, leaf: &str) -> bool {
    store
        .head(&format!("geospatial/ip2geo/geo/{version}/{leaf}"))
        .unwrap()
        .is_some()
}

#[test]
fn a_replaced_version_is_kept_for_the_grace_and_then_deleted_whole() {
    let (_, tables, store) = rig();
    // 20,000 records are three chunks.
    publish(&tables, "v1", &csv(20_000, "a"));
    assert!(exists(&store, "v1", "v4/rec-00000002"));
    publish(&tables, "v2", &csv(10, "b"));
    assert!(exists(&store, "v1", "v4.idx"), "kept for in-flight lookups");
    // Inside the grace nothing goes.
    assert_eq!(tables.reclaim("geo", 0, GRACE).unwrap(), 0);
    assert!(exists(&store, "v1", "v4.idx"));
    // After it, every object of v1 goes and v2 stays.
    let gone = tables.reclaim("geo", FAR, GRACE).unwrap();
    assert_eq!(gone, 3 + 2, "three chunks and two indexes");
    for leaf in [
        "v4/rec-00000000",
        "v4/rec-00000001",
        "v4/rec-00000002",
        "v4.idx",
        "v6.idx",
    ] {
        assert!(!exists(&store, "v1", leaf), "{leaf}");
    }
    assert!(exists(&store, "v2", "v4.idx"));
    let table = tables.open("geo").unwrap().unwrap();
    assert_eq!(table.marker().version, "v2");
    assert!(table.lookup("0.0.0.9".parse().unwrap()).unwrap().is_some());
    // Nothing is left to reclaim, and asking again deletes nothing.
    assert_eq!(tables.reclaim("geo", FAR, GRACE).unwrap(), 0);
}

#[test]
fn a_refresh_reclaims_the_versions_retired_long_enough_ago_and_costs_no_list() {
    let (emulator, tables, store) = rig();
    publish(&tables, "v1", &csv(10, "a"));
    publish(&tables, "v2", &csv(10, "b"));
    publish(&tables, "v3", &csv(10, "c"));
    // v1 and v2 are retired; the publishes ran at the real clock, a grace on.
    assert!(exists(&store, "v1", "v4.idx") && exists(&store, "v2", "v4.idx"));
    let lists = emulator.meter().count(S3Op::List);
    assert_eq!(tables.reclaim("geo", FAR, GRACE).unwrap(), 6);
    assert!(!exists(&store, "v1", "v4.idx") && !exists(&store, "v2", "v4.idx"));
    assert!(exists(&store, "v3", "v4.idx"));
    assert_eq!(
        emulator.meter().count(S3Op::List),
        lists,
        "keys are derived"
    );
}

#[test]
fn forgetting_a_datasource_deletes_the_current_and_the_retired_versions() {
    let (_, tables, store) = rig();
    publish(&tables, "v1", &csv(10, "a"));
    publish(&tables, "v2", &csv(10, "b"));
    assert!(tables.forget("geo").unwrap());
    assert!(tables.marker("geo").unwrap().is_none());
    for version in ["v1", "v2"] {
        for leaf in ["v4/rec-00000000", "v4.idx", "v6.idx"] {
            assert!(!exists(&store, version, leaf), "{version} {leaf}");
        }
    }
    assert!(!tables.forget("geo").unwrap(), "nothing to forget");
}

#[test]
fn a_datasource_with_nothing_retired_costs_one_read() {
    let (emulator, tables, _) = rig();
    publish(&tables, "v1", &csv(10, "a"));
    let before = emulator.meter().count(S3Op::Get) + emulator.meter().count(S3Op::GetRange);
    assert_eq!(tables.reclaim("geo", FAR, GRACE).unwrap(), 0);
    let after = emulator.meter().count(S3Op::Get) + emulator.meter().count(S3Op::GetRange);
    assert!(after - before <= 1, "{}", after - before);
}

/// With the marker and retired registers on a register-only state store,
/// a replaced version is kept, then reclaimed, a bad version changes
/// nothing, and forgetting removes the rest; no register is in the bucket.
#[test]
fn the_version_cycle_holds_with_registers_in_the_state_store() {
    let (_, tables, store) = rig();
    let state: Arc<dyn oss_blob::state::StateStore> =
        Arc::new(oss_blob::state::MemState::new(1 << 20));
    let tables = tables.with_state(state);
    publish(&tables, "v1", &csv(20_000, "a"));
    publish(&tables, "v2", &csv(10, "b"));
    assert_eq!(tables.reclaim("geo", 0, GRACE).unwrap(), 0);
    // Both registers exist now (v1 is retired), and neither in the bucket.
    for leaf in ["marker", "retired"] {
        let key = format!("geospatial/ip2geo/geo/{leaf}");
        assert!(store.head(&key).unwrap().is_none(), "{leaf} in the bucket");
    }
    assert_eq!(tables.reclaim("geo", FAR, GRACE).unwrap(), 3 + 2);
    let bad = "cidr,city\n1.0.0.0/24,x\n1.0.0.0/24,y\n";
    assert!(
        tables
            .publish("geo", "v3", bad.as_bytes(), bad.as_bytes())
            .is_err()
    );
    assert_eq!(tables.marker("geo").unwrap().unwrap().version, "v2");
    assert!(tables.forget("geo").unwrap());
    assert!(tables.marker("geo").unwrap().is_none());
    assert!(!exists(&store, "v2", "v4.idx"));
}
