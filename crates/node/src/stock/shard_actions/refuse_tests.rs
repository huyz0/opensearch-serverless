//! Another node's exception is passed on in a form this node can write,
//! and a conflict is written as a Java engine writes one.

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::Output;

use oss_stock_wire::shard::{Index, ShardId};

use super::refuse::{conflict_on, writable};

fn of(kind: ExceptionKind, message: &str, cause: Option<RemoteException>) -> RemoteException {
    RemoteException {
        kind: Some(kind),
        message: Some(message.to_owned()),
        cause: cause.map(Box::new),
        complete: true,
        ..RemoteException::default()
    }
}

fn writes(e: &RemoteException) -> bool {
    let mut bytes = Vec::new();
    e.write(&mut Output::new(&mut bytes, 1 << 16)).is_ok()
}

#[test]
fn a_managers_out_of_bounds_failure_is_told_as_an_illegal_state() {
    // As a Java manager answered a malformed mapping update: a
    // RemoteTransportException around an ArrayIndexOutOfBoundsException.
    let answered = of(
        ExceptionKind::OpenSearch(103),
        "[stock-1][127.0.0.1:19301][indices:admin/mapping/auto_put]",
        Some(of(
            ExceptionKind::Jdk(11),
            "Index 34 out of bounds for length 7",
            None,
        )),
    );
    assert!(!writes(&answered));
    let passed = writable(&answered);
    assert!(writes(&passed));
    assert_eq!(passed.kind, Some(ExceptionKind::Jdk(14)));
    let words = passed.message.unwrap_or_default();
    assert!(words.contains("Index 34 out of bounds"), "{words}");
}

#[test]
fn a_mapper_failure_is_passed_on_as_itself_without_its_wrapper() {
    let mapper = of(ExceptionKind::OpenSearch(126), "failed to parse", None);
    let answered = of(
        ExceptionKind::OpenSearch(103),
        "[m][addr][auto_put]",
        Some(mapper.clone()),
    );
    assert_eq!(writable(&answered), mapper);
}

#[test]
fn an_exception_with_fields_of_its_own_is_told_as_an_illegal_state() {
    // Id 1 is not among those written with no fields of their own.
    let own = of(ExceptionKind::OpenSearch(1), "own fields", None);
    let passed = writable(&own);
    assert_eq!(passed.kind, Some(ExceptionKind::Jdk(14)));
    assert!(writes(&passed));
}

fn logs_shard_2() -> ShardId {
    ShardId {
        index: Index {
            name: "logs".to_owned(),
            uuid: "uuid-logs".to_owned(),
        },
        id: 2,
    }
}

#[test]
fn a_conflict_is_written_as_java_writes_one_set_on_its_shard() {
    // The item failure of crates/stock-wire/tests/fixtures/bulk-get.txt's
    // `bulk_shard_response` row, as Java 3.10.0 wrote it: the message, no
    // cause, then the index, shard and uuid as metadata.
    let java = "01003401635b365d3a2076657273696f6e20636f6e666c6963742c2076657273696f6e20636f6e666c6963742c2063757272656e742076657273696f6e205b335d20697320646966666572656e74207468616e20746865206f6e652070726f7669646564205b325d0000000003106f70656e7365617263682e696e64657801046c6f6773106f70656e7365617263682e7368617264010132156f70656e7365617263682e696e6465785f757569640109757569642d6c6f6773";
    let words = "[6]: version conflict, version conflict, current version [3] is different than the one provided [2]";
    let ours = conflict_on(&logs_shard_2(), "6", words);
    let mut bytes = Vec::new();
    ours.write(&mut Output::new(&mut bytes, 1 << 16)).unwrap();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, java);
}

#[test]
fn a_conflict_s_words_are_prefixed_with_its_id_once() {
    let bare = conflict_on(
        &logs_shard_2(),
        "7",
        "document already exists (current version [1])",
    );
    assert_eq!(
        bare.exception.message.as_deref(),
        Some("[7]: version conflict, document already exists (current version [1])")
    );
    let prefixed = conflict_on(
        &logs_shard_2(),
        "7",
        "[7]: version conflict, document already exists (current version [1])",
    );
    assert_eq!(prefixed.exception.message, bare.exception.message);
}
