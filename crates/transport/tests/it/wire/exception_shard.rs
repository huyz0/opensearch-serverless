//! The shard or index an exception is set on: Java's metadata keys, written
//! and read.

use oss_transport::exception::{
    ExceptionIndex, ExceptionKind, ExceptionShard, RemoteException, SetOn,
};
use oss_transport::stream::{Input, Output};

use crate::wire::{bytes, hex, rows};

#[test]
fn the_shard_a_java_exception_is_set_on_is_read_from_its_metadata() {
    // IllegalIndexShardStateException on [logs][0] (uuid-1), recorded from
    // Java 3.10.0, whose constructor sets the shard.
    let rows = rows("exception-fields.txt");
    let row = rows
        .iter()
        .find(|r| r[1] == "IllegalIndexShardStateException")
        .unwrap();
    let recorded = bytes(&row[2]);
    let read = RemoteException::read(&mut Input::new(&recorded))
        .unwrap()
        .unwrap();
    let shard = read.shard().expect("set on its shard");
    assert_eq!(
        (shard.index.as_str(), shard.uuid.as_str(), shard.shard),
        ("logs", "uuid-1", 0)
    );
}

#[test]
fn an_exception_set_on_a_shard_is_written_as_java_writes_one() {
    // The version conflict a Java 3.10.0 engine wrote on [logs][2]
    // (crates/stock-wire/tests/fixtures/bulk-get.txt, bulk_shard_response):
    // the message, no cause, frames, suppressed or headers, then the
    // index, shard and uuid as metadata, in that order.
    let java = "01003401635b365d3a2076657273696f6e20636f6e666c6963742c2076657273696f6e20636f6e666c6963742c2063757272656e742076657273696f6e205b335d20697320646966666572656e74207468616e20746865206f6e652070726f7669646564205b325d0000000003106f70656e7365617263682e696e64657801046c6f6773106f70656e7365617263682e7368617264010132156f70656e7365617263682e696e6465785f757569640109757569642d6c6f6773";
    let conflict = RemoteException {
        kind: Some(ExceptionKind::OpenSearch(52)),
        message: Some("[6]: version conflict, version conflict, current version [3] is different than the one provided [2]".to_owned()),
        set_on: Some(Box::new(SetOn::Shard(ExceptionShard {
            index: "logs".to_owned(),
            uuid: "uuid-logs".to_owned(),
            shard: 2,
        }))),
        complete: true,
        ..RemoteException::default()
    };
    let mut written = Vec::new();
    conflict
        .write(&mut Output::new(&mut written, 1 << 16))
        .unwrap();
    assert_eq!(hex(&written), java);
    let read = RemoteException::read(&mut Input::new(&written))
        .unwrap()
        .unwrap();
    assert_eq!(read, conflict);
}

#[test]
fn metadata_naming_no_whole_shard_sets_none_and_is_read_past() {
    // A version conflict (52) with no message, cause, frames, suppressed
    // or headers, then a metadata map, then one byte after the exception.
    let with = |entries: &[(&str, &[&str])]| {
        let mut out = Vec::new();
        let mut w = Output::new(&mut out, 1 << 16);
        w.bool(true).unwrap();
        w.vint(0).unwrap();
        w.vint(52).unwrap();
        w.optional_string(None).unwrap();
        w.bool(false).unwrap();
        for _ in 0..3 {
            w.count(0).unwrap();
        }
        w.count(entries.len()).unwrap();
        for (key, values) in entries {
            w.string(key).unwrap();
            w.string_array(values).unwrap();
        }
        w.bool(true).unwrap();
        out
    };
    let cases: [&[(&str, &[&str])]; 4] = [
        // An index with its uuid and no shard.
        &[
            ("opensearch.index", &["logs"]),
            ("opensearch.index_uuid", &["u"]),
        ],
        // The uuid missing.
        &[
            ("opensearch.index", &["logs"]),
            ("opensearch.shard", &["1"]),
        ],
        // A shard number that is not one.
        &[
            ("opensearch.index", &["logs"]),
            ("opensearch.shard", &["one"]),
            ("opensearch.index_uuid", &["u"]),
        ],
        // Other keys alone.
        &[("opensearch.other", &["x"])],
    ];
    for entries in cases {
        let encoded = with(entries);
        let mut input = Input::new(&encoded);
        let read = RemoteException::read(&mut input).unwrap().unwrap();
        assert_eq!(read.shard(), None, "{entries:?}");
        let keys = |key| entries.iter().any(|(k, _)| *k == key);
        let whole_index = keys("opensearch.index_uuid") && !keys("opensearch.shard");
        assert_eq!(read.index().is_some(), whole_index, "{entries:?}");
        if whole_index {
            let index = read.index().unwrap();
            assert_eq!((index.name.as_str(), index.uuid.as_str()), ("logs", "u"));
        }
        assert!(read.complete);
        assert!(input.bool("the byte after").unwrap(), "{entries:?}");
    }
    let whole = with(&[
        ("opensearch.other", &["x"]),
        ("opensearch.index_uuid", &["u"]),
        ("opensearch.shard", &["1"]),
        ("opensearch.index", &["logs"]),
    ]);
    let read = RemoteException::read(&mut Input::new(&whole))
        .unwrap()
        .unwrap();
    assert_eq!(read.shard().map(|s| s.shard), Some(1));
    assert_eq!(read.index(), None, "the shard names it");
}

#[test]
fn an_exception_set_on_an_index_is_written_as_java_writes_one() {
    // `new IndexNotFoundException(new Index("logs", "uuid-logs"), new
    // IllegalStateException("why"))` and `new IndexNotFoundException("logs")`,
    // written by Java 3.10.0's `writeException` with no stack traces.
    let caused = "01001001146e6f207375636820696e646578205b6c6f67735d010e010377687900000000000002106f70656e7365617263682e696e64657801046c6f6773156f70656e7365617263682e696e6465785f757569640109757569642d6c6f6773";
    let by_name = "01001001146e6f207375636820696e646578205b6c6f67735d0000000002106f70656e7365617263682e696e64657801046c6f6773156f70656e7365617263682e696e6465785f7575696401045f6e615f";
    let missing = |index, cause| RemoteException {
        kind: Some(ExceptionKind::OpenSearch(16)),
        message: Some("no such index [logs]".to_owned()),
        set_on: Some(Box::new(SetOn::Index(index))),
        cause,
        complete: true,
        ..RemoteException::default()
    };
    let why = RemoteException {
        kind: Some(ExceptionKind::Jdk(14)),
        message: Some("why".to_owned()),
        complete: true,
        ..RemoteException::default()
    };
    let with_uuid = ExceptionIndex {
        name: "logs".to_owned(),
        uuid: "uuid-logs".to_owned(),
    };
    for (exception, java) in [
        (missing(with_uuid, Some(Box::new(why))), caused),
        (missing(ExceptionIndex::named("logs"), None), by_name),
    ] {
        let mut written = Vec::new();
        exception
            .write(&mut Output::new(&mut written, 1 << 16))
            .unwrap();
        assert_eq!(hex(&written), java);
        let read = RemoteException::read(&mut Input::new(&written)).unwrap();
        assert_eq!(read, Some(exception));
    }
}
