//! docs/specs/geospatial AC-7: a bulk's `ip2geo` lookups through a node.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_node::assemble::Config;
use oss_node::ip2geo::TableStore;

use crate::assemble::{call, config, start_with};

/// One /24 in each of the /16s `1.0` to `4.0`.
const CSV: &str = "cidr,city\n1.0.0.0/24,A\n2.0.0.0/24,B\n3.0.0.0/24,C\n4.0.0.0/24,D\n";

#[test]
fn a_bulk_annotates_within_the_bucket_bound_and_counts_what_it_skipped() {
    let on = Config {
        ingest_pipelines: true,
        geo_max_buckets: 2,
        ..config()
    };
    let (r, emulator) = start_with(on, 256 << 20);
    emulator
        .create_register(
            "indices/docs",
            br#"{"name":"docs","uuid":"docs-uuid","number_of_shards":1,"mapping":"{\"properties\":{\"n\":{\"type\":\"integer\"}}}","settings":{}}"#,
        )
        .expect("descriptor");
    let store: Arc<dyn BlobStore> = emulator;
    TableStore::new(&store, "")
        .unwrap()
        .publish("geo", "v1", CSV.as_bytes(), CSV.as_bytes())
        .unwrap();
    let made = call(
        &r,
        "PUT",
        "/_ingest/pipeline/geo",
        Some(
            r#"{"processors":[{"ip2geo":{"field":"ip","datasource":"geo","target_field":"where"}}]}"#,
        ),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let mut bulk = String::new();
    for (id, ip) in [
        (1, "1.0.0.5"),
        (2, "2.0.0.5"),
        (3, "3.0.0.5"),
        (4, "1.0.0.9"),
        (5, "4.0.0.5"),
    ] {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{id}\",\"pipeline\":\"geo\"}}}}\n{{\"n\":{id},\"ip\":\"{ip}\"}}\n"
        ));
    }
    let put = call(&r, "POST", "/docs/_bulk", Some(&bulk));
    assert_eq!(put.status, 200, "{}", put.text());
    assert!(
        put.text().contains(r#""ip2geo_skipped":2"#),
        "{}",
        put.text()
    );
    let city = |id: u32| call(&r, "GET", &format!("/docs/_doc/{id}"), None).text();
    assert!(city(1).contains(r#""where":{"city":"A"}"#), "{}", city(1));
    assert!(city(2).contains(r#""where":{"city":"B"}"#), "{}", city(2));
    assert!(
        city(4).contains(r#""where":{"city":"A"}"#),
        "a bucket already read answers again"
    );
    for skipped in [3, 5] {
        assert!(!city(skipped).contains("where"), "{}", city(skipped));
    }
    // A bulk that skips nothing says nothing of it.
    let clean = call(
        &r,
        "POST",
        "/docs/_bulk",
        Some("{\"index\":{\"_id\":\"9\",\"pipeline\":\"geo\"}}\n{\"n\":9,\"ip\":\"1.0.0.7\"}\n"),
    );
    assert!(!clean.text().contains("ip2geo_skipped"), "{}", clean.text());
}
