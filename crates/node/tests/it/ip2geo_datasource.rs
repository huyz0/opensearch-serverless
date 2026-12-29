//! The definitions of ip2geo datasources: create, change, read, list, delete
//! and the most a deployment holds.

#![cfg(feature = "coordinator")]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_node::ip2geo::{DEFAULT_ENDPOINT, Datasources, Definition, PutError, TableStore};

fn store() -> Arc<dyn BlobStore> {
    Arc::new(Emulator::new(8 << 20, 1))
}

fn def(endpoint: &str, days: u64) -> Definition {
    Definition {
        endpoint: endpoint.to_owned(),
        update_interval_in_days: days,
    }
}

#[test]
fn a_definition_is_created_changed_read_and_deleted() {
    let s = store();
    let sources = Datasources::new(&s, "").unwrap();
    assert_eq!(sources.get("geo").unwrap(), None);
    let first = def("https://example.org/m.json", 5);
    assert!(sources.put("geo", &first).unwrap(), "created");
    assert_eq!(sources.get("geo").unwrap(), Some(first));
    let second = def("https://example.org/n.json", 2);
    assert!(
        !sources.put("geo", &second).unwrap(),
        "changed, not created"
    );
    assert_eq!(sources.get("geo").unwrap(), Some(second));
    assert!(sources.delete("geo").unwrap());
    assert!(!sources.delete("geo").unwrap(), "already gone");
    assert_eq!(sources.get("geo").unwrap(), None);
}

#[test]
fn the_default_definition_names_the_stock_endpoint_and_three_days() {
    let d = Definition::default();
    assert_eq!(d.endpoint, DEFAULT_ENDPOINT);
    assert_eq!(d.update_interval_in_days, 3);
}

#[test]
fn a_definition_that_is_not_valid_is_refused() {
    let s = store();
    let sources = Datasources::new(&s, "").unwrap();
    for (name, d) in [
        ("Geo", def("https://e.org/m.json", 3)),
        ("geo", def("", 3)),
        ("geo", def("ftp://e.org/m.json", 3)),
        ("geo", def("https://e.org/m.json", 0)),
        ("geo", def("https://e.org/m.json", 3651)),
    ] {
        assert!(
            matches!(sources.put(name, &d), Err(PutError::Invalid(_))),
            "{name} {d:?}"
        );
    }
    assert_eq!(sources.get("geo").unwrap(), None);
}

#[test]
fn a_deployment_holds_at_most_ten_and_a_change_is_not_a_new_one() {
    let s = store();
    let sources = Datasources::new(&s, "t/").unwrap();
    let d = def("https://e.org/m.json", 3);
    for i in 0..10 {
        assert!(sources.put(&format!("d{i}"), &d).unwrap());
    }
    assert!(matches!(sources.put("d10", &d), Err(PutError::Limit(10))));
    assert!(!sources.put("d3", &def("https://e.org/n.json", 1)).unwrap());
    assert_eq!(sources.names().unwrap().len(), 10);
    assert!(sources.delete("d0").unwrap());
    assert!(sources.put("d10", &d).unwrap());
}

#[test]
fn deleting_a_datasource_removes_its_table_marker_too() {
    let s = store();
    let sources = Datasources::new(&s, "").unwrap();
    let tables = TableStore::new(&s, "").unwrap();
    sources.put("geo", &Definition::default()).unwrap();
    tables
        .publish(
            "geo",
            "v1",
            "cidr,city\n1.0.0.0/24,A\n".as_bytes(),
            "cidr,city\n1.0.0.0/24,A\n".as_bytes(),
        )
        .unwrap();
    assert!(tables.marker("geo").unwrap().is_some());
    assert!(sources.delete("geo").unwrap());
    assert!(tables.marker("geo").unwrap().is_none());
}
