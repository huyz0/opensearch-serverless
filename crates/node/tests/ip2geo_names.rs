//! The names of ip2geo datasources when their registers are in the plugin
//! state store: each name once, the most a deployment holds, and what
//! listing costs when the registers share the bucket with the tables.

#![cfg(feature = "coordinator")]

use std::sync::Arc;

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_node::ip2geo::{Datasources, Definition, MAX_DATASOURCES, PutError};

fn def() -> Definition {
    Definition {
        endpoint: "https://e.org/m.json".to_owned(),
        update_interval_in_days: 3,
    }
}

/// AC-9: on a state store holding only registers, every register kind of
/// every datasource is present, each name comes back once, and one more
/// datasource is refused.
#[test]
fn each_name_comes_back_once_at_the_most_and_one_more_is_refused() {
    let emulator = Arc::new(Emulator::new(8 << 20, 1));
    let blob: Arc<dyn BlobStore> = emulator.clone();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let sources = Datasources::new(&blob, "t/")
        .unwrap()
        .with_state(Arc::clone(&state));
    for i in 0..MAX_DATASOURCES {
        let name = format!("d{i}");
        assert!(sources.put(&name, &def()).unwrap());
        for leaf in ["marker", "retired"] {
            let key = format!("t/geospatial/ip2geo/{name}/{leaf}");
            state.create(&key, b"{}").unwrap();
        }
    }
    let names = sources.names().unwrap();
    let want: Vec<String> = (0..MAX_DATASOURCES).map(|i| format!("d{i}")).collect();
    assert_eq!(names, want, "each datasource once, in key order");
    assert!(matches!(
        sources.put("d99", &def()),
        Err(PutError::Limit(MAX_DATASOURCES))
    ));
    assert!(!sources.put("d3", &def()).unwrap(), "a change is not new");
    assert_eq!(
        emulator.meter().count(S3Op::Put) + emulator.meter().count(S3Op::List),
        0,
        "no register and no listing reached the bucket"
    );
}

/// On the default state store the registers share the bucket with the
/// tables' objects: every name still comes back, at most one LIST a
/// datasource and one that finds the end.
#[test]
fn names_skip_past_table_objects_at_one_list_a_datasource() {
    let emulator = Arc::new(Emulator::new(8 << 20, 1));
    let blob: Arc<dyn BlobStore> = emulator.clone();
    let sources = Datasources::new(&blob, "").unwrap();
    let mut buf = vec![0u8; 64];
    let held = MAX_DATASOURCES - 1;
    for i in 0..held {
        let name = format!("d{i}");
        assert!(sources.put(&name, &def()).unwrap());
        // More objects than a page, sorting before and after the registers.
        for version in ["a1", "z1"] {
            for chunk in 0..40 {
                let key = format!("geospatial/ip2geo/{name}/{version}/rec-{chunk:08}");
                blob.put(&key, &mut SliceSource::new(b"x"), &mut buf)
                    .unwrap();
            }
        }
    }
    let before = emulator.meter().count(S3Op::List);
    let names = sources.names().unwrap();
    let lists = emulator.meter().count(S3Op::List) - before;
    let want: Vec<String> = (0..held).map(|i| format!("d{i}")).collect();
    assert_eq!(names, want);
    assert!(
        lists <= held as u64 + 1,
        "{lists} LISTs for {held} datasources"
    );
    oss_testkit::budget::check(
        "ip2geo.names.lists",
        lists,
        "one LIST a datasource whose tables outgrow a page, and one that finds the end",
    );
    assert!(sources.put("d98", &def()).unwrap(), "the last one fits");
    assert!(matches!(
        sources.put("d99", &def()),
        Err(PutError::Limit(MAX_DATASOURCES))
    ));
}

/// A name that another starts with, followed by `-` (the one name byte
/// below `/`), and more names than the most, on the default state store:
/// each name once, in key order, and the walk stops at one more than the
/// most.
#[test]
fn names_that_share_a_start_and_too_many_names_stop_at_one_more() {
    let emulator = Arc::new(Emulator::new(8 << 20, 1));
    let blob: Arc<dyn BlobStore> = emulator.clone();
    let sources = Datasources::new(&blob, "").unwrap();
    let mut buf = vec![0u8; 64];
    let mut all: Vec<String> = vec!["d1".to_owned(), "d1-x".to_owned()];
    all.extend((2..MAX_DATASOURCES + 3).map(|i| format!("e{i:02}")));
    for name in &all {
        // Written as registers directly: past the most, put refuses them.
        let key = format!("geospatial/ip2geo/{name}/datasource");
        let made = blob.create_register(&key, b"{}").unwrap();
        assert!(matches!(made, oss_blob::SwapOutcome::Applied(_)));
        for chunk in 0..40 {
            let key = format!("geospatial/ip2geo/{name}/v1/rec-{chunk:08}");
            blob.put(&key, &mut SliceSource::new(b"x"), &mut buf)
                .unwrap();
        }
    }
    // Key order: a name's keys sort by the name followed by '/'.
    all.sort_by_key(|n| format!("{n}/"));
    assert_eq!(&all[..2], ["d1-x", "d1"], "'-' sorts before '/'");
    let names = sources.names().unwrap();
    assert_eq!(names, all[..MAX_DATASOURCES + 1].to_vec());
}
