//! What a request's ip2geo lookups cost: tables opened once, buckets read
//! once, and no more than the bound.

#![cfg(feature = "coordinator")]
// ARITH: test sizes are small and fixed.
#![allow(clippy::arithmetic_side_effects)]

use std::net::IpAddr;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_coordinator::ingest::{GeoAnswer, GeoLookup};
use oss_node::ip2geo::{RequestGeo, TableStore};

/// One /24 in each of the /16s `1.0` to `70.0`.
fn csv() -> String {
    let mut out = String::from("cidr,city\n");
    for i in 1..=70u32 {
        out.push_str(&format!("{i}.0.0.0/24,c{i}\n"));
    }
    out
}

fn rig() -> (Arc<Emulator>, Arc<TableStore>) {
    let emulator = Arc::new(Emulator::new(8 << 20, 1));
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as _;
    let tables = Arc::new(TableStore::new(&store, "").unwrap());
    let data = csv();
    tables
        .publish("geo", "v1", data.as_bytes(), data.as_bytes())
        .unwrap();
    (emulator, tables)
}

fn requests(e: &Emulator) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head, S3Op::Put]
        .iter()
        .map(|op| e.meter().count(*op))
        .sum()
}

fn ask(geo: &RequestGeo, ds: &str, addr: &str) -> Result<GeoAnswer, String> {
    geo.lookup(ds, addr.parse::<IpAddr>().unwrap())
}

#[test]
fn a_bucket_is_read_once_and_a_request_reads_at_most_the_bound() {
    let (emulator, tables) = rig();
    let before = requests(&emulator);
    let geo = RequestGeo::new(&tables, 64);
    let mut found = 0;
    for _doc in 0..3 {
        for i in 1..=70u32 {
            if let GeoAnswer::Found(pairs) = ask(&geo, "geo", &format!("{i}.0.0.5")).unwrap() {
                assert_eq!(pairs, vec![("city".to_owned(), format!("c{i}"))]);
                found += 1;
            }
        }
    }
    assert_eq!(found, 64 * 3, "the first 64 buckets answer every time");
    assert_eq!(geo.skipped(), 6 * 3, "the other 6 are skipped, each time");
    // The marker, the index, and one ranged read for each bucket.
    assert!(
        requests(&emulator) - before <= 1 + 1 + 64,
        "{}",
        requests(&emulator) - before
    );
}

#[test]
fn an_address_no_range_holds_is_not_found_and_a_missing_datasource_is_named() {
    let (emulator, tables) = rig();
    let geo = RequestGeo::new(&tables, 64);
    assert_eq!(ask(&geo, "geo", "1.0.9.9").unwrap(), GeoAnswer::NotFound);
    assert_eq!(ask(&geo, "geo", "200.1.1.1").unwrap(), GeoAnswer::NotFound);
    let after_two = requests(&emulator);
    assert_eq!(ask(&geo, "geo", "1.0.9.9").unwrap(), GeoAnswer::NotFound);
    assert_eq!(
        requests(&emulator),
        after_two,
        "a bucket read is not read again"
    );
    assert_eq!(
        ask(&geo, "nope", "1.0.0.5").unwrap_err(),
        "datasource [nope] does not exist"
    );
    let after_missing = requests(&emulator);
    assert!(ask(&geo, "nope", "2.0.0.5").is_err());
    assert_eq!(
        requests(&emulator),
        after_missing,
        "a missing one is asked once"
    );
    assert_eq!(geo.skipped(), 0);
}

#[test]
fn a_bucket_over_the_byte_budget_is_skipped() {
    let (_, tables) = rig();
    let geo = RequestGeo::with_limits(&tables, 64, 1);
    assert_eq!(ask(&geo, "geo", "1.0.0.5").unwrap(), GeoAnswer::Skipped);
    assert_eq!(geo.skipped(), 1);
}
