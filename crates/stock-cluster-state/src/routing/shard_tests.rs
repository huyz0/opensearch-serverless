use oss_transport::exception::{ExceptionKind, ids};

use super::*;

fn failure(id: i32) -> Vec<u8> {
    let exception = RemoteException {
        kind: Some(ExceptionKind::OpenSearch(id)),
        message: Some("shard failed".into()),
        ..RemoteException::default()
    };
    let mut buf = Vec::new();
    exception.write(&mut Output::new(&mut buf, 1024)).unwrap();
    buf
}

fn info(failure: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 1024);
    out.byte(9).unwrap(); // ALLOCATION_FAILED
    out.long(1_700_000_000_000).unwrap();
    out.bool(false).unwrap();
    out.optional_string(Some("failed")).unwrap();
    out.bytes(failure).unwrap();
    out.vint(1).unwrap();
    out.byte(0).unwrap();
    out.count(1).unwrap();
    out.string("node-a").unwrap();
    buf
}

#[test]
fn an_unassigned_failure_writes_back_its_bytes() {
    let bytes = info(&failure(ids::TRANSPORT));
    let mut input = Input::new(&bytes);
    let read = UnassignedInfo::read(&mut input).unwrap();
    assert_eq!(input.remaining(), 0);
    let raw = read.failure.as_ref().unwrap();
    assert_eq!(raw.summary.message.as_deref(), Some("shard failed"));
    let mut again = Vec::new();
    read.write(&mut Output::new(&mut again, 1024)).unwrap();
    assert_eq!(again, bytes);
}

#[test]
fn common_allocation_failures_decode() {
    // ShardLockObtainFailedException (147), RecoveryFailedException (44),
    // IndexShardRecoveryException (106): no fields of their own.
    for id in [147, 44, 106] {
        let bytes = info(&failure(id));
        let read = UnassignedInfo::read(&mut Input::new(&bytes)).unwrap();
        assert!(read.failure.unwrap().summary.complete);
    }
}

#[test]
fn a_failure_the_transport_cannot_measure_is_refused() {
    // An OpenSearch exception with its own unknown fields: where it ends
    // cannot be found.
    // Present, OpenSearch key 0, id 1000 (vint), no message, no cause, no
    // traces, suppressed, headers or metadata.
    let bytes = info(&[1, 0, 0xE8, 0x07, 0, 0, 0, 0, 0, 0]);
    assert!(matches!(
        UnassignedInfo::read(&mut Input::new(&bytes)),
        Err(StateError::Unsupported { .. })
    ));
}

#[test]
fn bad_reasons_statuses_and_states_are_refused() {
    let mut bytes = info(&[0]);
    bytes[0] = REASONS;
    assert!(UnassignedInfo::read(&mut Input::new(&bytes)).is_err());
    let mut bytes = info(&[0]);
    let status_at = bytes.len() - 1 - 1 - 1 - "node-a".len();
    bytes[status_at] = STATUSES;
    assert!(UnassignedInfo::read(&mut Input::new(&bytes)).is_err());

    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 64);
    out.optional_string(None).unwrap();
    out.optional_string(None).unwrap();
    out.bool(true).unwrap();
    out.bool(false).unwrap();
    out.byte(6).unwrap();
    assert!(ShardRouting::read(&mut Input::new(&buf)).is_err());
}

#[test]
fn a_routing_whose_parts_disagree_with_its_state_is_not_written() {
    let started = ShardRouting {
        current_node_id: Some("n".into()),
        relocating_node_id: None,
        primary: true,
        search_only: false,
        state: state::STARTED,
        recovery_source: None,
        unassigned_info: None,
        allocation_id: Some(AllocationId {
            id: "a".into(),
            relocation_id: None,
            split_child_ids: Some(vec!["c".into()]),
            parent_id: None,
        }),
        expected_shard_size: None,
    };
    let mut buf = Vec::new();
    started.write(&mut Output::new(&mut buf, 1024)).unwrap();
    let mut input = Input::new(&buf);
    assert_eq!(ShardRouting::read(&mut input).unwrap(), started);

    let with_source = ShardRouting {
        recovery_source: Some(RecoverySource::Peer),
        ..started.clone()
    };
    assert!(
        with_source
            .write(&mut Output::new(&mut Vec::new(), 1024))
            .is_err()
    );
    let with_size = ShardRouting {
        expected_shard_size: Some(1),
        ..started
    };
    assert!(
        with_size
            .write(&mut Output::new(&mut Vec::new(), 1024))
            .is_err()
    );
}
