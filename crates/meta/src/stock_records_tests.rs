//! The records' key, bounded read and parse; compiled only under
//! `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, SliceSource};

use super::*;

fn put(store: &dyn BlobStore, key: &str, body: &[u8]) {
    let mut buf = vec![0_u8; 4096];
    store
        .put(key, &mut SliceSource::new(body), &mut buf)
        .expect("put");
}

#[test]
fn an_id_must_be_one_short_plain_segment() {
    assert_eq!(
        stock_record_key("s/", "r-1_A").expect("key"),
        "s/stock-index-settings/r-1_A"
    );
    for bad in ["", "a/b", "..", "a.b", &"x".repeat(65)] {
        assert!(stock_record_key("s/", bad).is_err(), "{bad:?}");
    }
    assert!(stock_record_key("s/", &"x".repeat(64)).is_ok());
}

#[test]
fn a_record_is_read_whole_absent_as_none_and_refused_past_its_bound() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 24, 5));
    assert_eq!(
        read_stock_record(store.as_ref(), "s/", "r1").expect("read"),
        None
    );
    put(store.as_ref(), "s/stock-index-settings/r1", br#"{"a":"b"}"#);
    assert_eq!(
        read_stock_record(store.as_ref(), "s/", "r1").expect("read"),
        Some(br#"{"a":"b"}"#.to_vec())
    );
    // A stock member writes records of up to 64 KiB.
    let fits = vec![b' '; 65_536];
    put(store.as_ref(), "s/stock-index-settings/r2", &fits);
    assert!(read_stock_record(store.as_ref(), "s/", "r2").is_ok());
    let over = vec![b' '; MAX_STOCK_RECORD_BYTES + 1];
    put(store.as_ref(), "s/stock-index-settings/r3", &over);
    let refused = read_stock_record(store.as_ref(), "s/", "r3").expect_err("too large");
    assert!(refused.contains("too large"), "{refused}");
    assert!(read_stock_record(store.as_ref(), "s/", "a/b").is_err());
}

#[test]
fn only_an_object_of_text_values_parses() {
    assert_eq!(
        parse_stock_record(br#"{"b":"2","a":"1"}"#).expect("parsed"),
        [
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "2".to_owned())
        ]
    );
    for bad in [
        &br#"{"a":1}"#[..],
        br#"{"a":true}"#,
        br#"{"a":null}"#,
        br#"{"a":{"b":"c"}}"#,
        br#"{"a":["b"]}"#,
        br#"["a"]"#,
        b"not json",
    ] {
        assert!(
            parse_stock_record(bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
}
