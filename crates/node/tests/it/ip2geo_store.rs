//! The ip2geo tables in an object store: publish, swap, and what a lookup costs.

#![cfg(feature = "coordinator")]
// ARITH: test sizes are small and fixed.
#![allow(clippy::arithmetic_side_effects)]

use std::net::IpAddr;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::ip2geo::{StoreError, TableStore};

const BASE: &str = "serverless/";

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

fn rig() -> (Arc<Emulator>, TableStore) {
    let emulator = Arc::new(Emulator::new(64 << 20, 1));
    let store: Arc<dyn BlobStore> = emulator.clone();
    (emulator, TableStore::new(&store, BASE).expect("store"))
}

fn publish(tables: &TableStore, name: &str, version: &str, text: &str) -> Result<(), StoreError> {
    tables
        .publish(name, version, text.as_bytes(), text.as_bytes())
        .map(|_| ())
}

fn city(table: &oss_node::ip2geo::Table, addr: &str) -> Option<String> {
    let found = table
        .lookup(addr.parse::<IpAddr>().unwrap())
        .expect("lookup")?;
    found.into_iter().find(|(k, _)| k == "city").map(|(_, v)| v)
}

#[test]
fn a_published_table_answers_across_its_chunks() {
    let (_, tables) = rig();
    assert!(tables.open("geo").unwrap().is_none());
    publish(&tables, "geo", "v1", &csv(20_000, "a")).expect("publish");
    let table = tables.open("geo").unwrap().expect("open");
    assert_eq!(table.marker().version, "v1");
    assert_eq!(table.marker().v4_ranges, 20_000);
    assert_eq!(table.marker().v6_ranges, 0);
    // 20,000 records of about 110 bytes are three chunks of one MiB at most.
    for i in [0u32, 1, 9_000, 9_999, 10_000, 19_999] {
        let a = i * 256 + 77;
        let addr = format!(
            "{}.{}.{}.{}",
            a >> 24,
            (a >> 16) & 255,
            (a >> 8) & 255,
            a & 255
        );
        assert_eq!(city(&table, &addr), Some(format!("a-{i}")), "{addr}");
    }
    assert_eq!(city(&table, "200.0.0.1"), None);
    assert_eq!(city(&table, "2001:db8::1"), None);
}

#[test]
fn a_cold_lookup_is_three_round_trips_and_a_warm_one_reads_only_its_span() {
    let (emulator, tables) = rig();
    publish(&tables, "geo", "v1", &csv(20_000, "a")).expect("publish");
    let count = |e: &Emulator| (e.meter().count(S3Op::Get), e.meter().count(S3Op::GetRange));
    let (g0, r0) = count(&emulator);
    let table = tables.open("geo").unwrap().expect("open");
    let (g1, r1) = count(&emulator);
    assert_eq!((g1 - g0, r1 - r0), (1, 0), "the marker");
    assert_eq!(city(&table, "0.0.5.9"), Some("a-5".to_owned()));
    let (g2, r2) = count(&emulator);
    assert_eq!(g2 - g1, 1, "the index");
    assert!((1..=2).contains(&(r2 - r1)), "{} ranged GETs", r2 - r1);
    assert_eq!(city(&table, "0.0.6.9"), Some("a-6".to_owned()));
    let (g3, r3) = count(&emulator);
    assert_eq!(g3 - g2, 0, "the index is held");
    assert!((1..=2).contains(&(r3 - r2)), "{} ranged GETs", r3 - r2);
    // A publish is one PUT a chunk, two indexes and the marker.
    assert_eq!(emulator.meter().count(S3Op::Put), 3 + 2 + 1);
}

#[test]
fn a_new_version_replaces_the_old_in_one_swap_and_a_bad_one_changes_nothing() {
    let (_, tables) = rig();
    publish(&tables, "geo", "v1", &csv(300, "a")).expect("v1");
    let old = tables.open("geo").unwrap().unwrap();
    publish(&tables, "geo", "v2", &csv(300, "b")).expect("v2");
    assert_eq!(
        city(&old, "0.0.0.1"),
        Some("a-0".to_owned()),
        "an open table keeps its version"
    );
    let new = tables.open("geo").unwrap().unwrap();
    assert_eq!(new.marker().version, "v2");
    assert_eq!(city(&new, "0.0.0.1"), Some("b-0".to_owned()));
    let bad = "cidr,city\n1.0.0.0/24,x\n1.0.0.0/24,y\n";
    let err = publish(&tables, "geo", "v3", bad).unwrap_err();
    assert_eq!(
        err.to_string(),
        "row 3: bad range: a range starts at or before the end of the one before"
    );
    assert_eq!(tables.marker("geo").unwrap().unwrap().version, "v2");
}

#[test]
fn a_mixed_file_serves_both_families_and_names_are_checked() {
    let (_, tables) = rig();
    let text = "cidr,city\n1.0.0.0/24,four\n2001:db8::/32,six\n";
    publish(&tables, "geo", "v1", text).expect("publish");
    let table = tables.open("geo").unwrap().unwrap();
    assert_eq!(city(&table, "1.0.0.200"), Some("four".to_owned()));
    assert_eq!(city(&table, "2001:db8:1::1"), Some("six".to_owned()));
    assert_eq!(city(&table, "2001:db9::1"), None);
    for (name, version) in [
        ("", "v"),
        ("Geo", "v"),
        ("a/b", "v"),
        ("geo", ""),
        ("geo", "V1"),
    ] {
        let e = publish(&tables, name, version, text).unwrap_err();
        assert!(matches!(e, StoreError::Name(_)), "{name} {version}");
        assert_eq!(
            e.to_string(),
            if name.is_empty() || name == "Geo" || name == "a/b" {
                "a datasource name is 1 to 64 of a-z, 0-9, '-' and '_'"
            } else {
                "a datasource version is 1 to 64 of a-z, 0-9, '-' and '_'"
            }
        );
    }
    let long = "a".repeat(65);
    assert!(publish(&tables, &long, "v1", text).is_err());
    assert!(publish(&tables, &"a".repeat(64), "v1", text).is_ok());
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    assert!(TableStore::new(&store, "no-slash").is_err());
    assert!(TableStore::new(&store, "").is_ok());
}

#[test]
fn a_damaged_marker_is_refused() {
    let emulator = Arc::new(Emulator::new(1 << 20, 1));
    let store: Arc<dyn BlobStore> = emulator;
    store
        .create_register(
            "serverless/geospatial/ip2geo/geo/marker",
            b"{\"version\":\"v1\"}",
        )
        .unwrap();
    let tables = TableStore::new(&store, BASE).unwrap();
    let e = tables.open("geo").err().expect("refused");
    assert_eq!(
        e.to_string(),
        "corrupt table: the datasource marker is damaged"
    );
}
