//! Another node's exception is passed on in a form this node can write.

use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::stream::Output;

use super::refuse::writable;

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
