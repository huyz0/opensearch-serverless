//! The count a migration asks of a target shard's holder. A Rust-only
//! action, so the checks are round trips and every shorter cut.

use oss_transport::actions::migrate::{
    ADOPT_ACTION, COUNT_ACTION, CountRequest, CountResponse, IDS_ACTION, IdsRequest, IdsResponse,
    NUDGE_ACTION, NudgeRequest, NudgeResponse, PageDoc,
};
use oss_transport::actions::tail::ShardRef;
use oss_transport::error::WireError;
use oss_transport::stream::{Input, Output, TaskId};

fn encode(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

fn read_whole<T>(encoded: &[u8], read: impl Fn(&mut Input<'_>) -> Result<T, WireError>) -> T {
    for cut in 0..encoded.len() {
        assert!(
            read(&mut Input::new(&encoded[..cut])).is_err(),
            "a cut at {cut} reads"
        );
    }
    let mut input = Input::new(encoded);
    let value = read(&mut input).unwrap();
    assert_eq!(input.remaining(), 0);
    value
}

#[test]
fn the_action_is_named_under_the_migrate_family() {
    assert_eq!(COUNT_ACTION, "internal:serverless/migrate/count");
}

#[test]
fn a_count_request_round_trips() {
    let request = CountRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: "logs-v2".into(),
            index_uuid: "u2".into(),
            shard: 4,
        },
        open: true,
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, CountRequest::read), request);
}

#[test]
fn a_count_and_a_refusal_round_trip() {
    for answer in [
        CountResponse::Counted(0),
        CountResponse::Counted(1 << 40),
        CountResponse::Refused("not held here".into()),
    ] {
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, CountResponse::read), answer);
    }
}

#[test]
fn a_count_past_the_wire_is_not_written() {
    let mut buf = Vec::new();
    assert!(
        CountResponse::Counted(u64::MAX)
            .write(&mut Output::new(&mut buf, 1 << 20))
            .is_err()
    );
}

#[test]
fn an_ids_request_round_trips_with_and_without_a_place() {
    assert_eq!(IDS_ACTION, "internal:serverless/migrate/ids");
    for after in [None, Some("d-17".to_owned())] {
        let request = IdsRequest {
            parent: TaskId::default(),
            shard: ShardRef {
                index_name: "dst".into(),
                index_uuid: "u3".into(),
                shard: 2,
            },
            after,
            max: 500,
        };
        let bytes = encode(|out| request.write(out));
        assert_eq!(read_whole(&bytes, IdsRequest::read), request);
    }
}

#[test]
fn a_page_and_a_refusal_round_trip() {
    for answer in [
        IdsResponse::Page(Vec::new()),
        IdsResponse::Page(vec![
            PageDoc {
                id: "a".into(),
                routing: None,
                version: 1,
            },
            PageDoc {
                id: "b".into(),
                routing: Some("r1".into()),
                version: 1 << 40,
            },
        ]),
        IdsResponse::Refused("not held here".into()),
    ] {
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, IdsResponse::read), answer);
    }
}

#[test]
fn a_nudge_and_its_answer_round_trip() {
    assert_eq!(NUDGE_ACTION, "internal:serverless/migrate/nudge");
    assert_eq!(ADOPT_ACTION, "internal:serverless/migrate/adopt");
    let request = NudgeRequest {
        parent: TaskId::default(),
        id: "move-a".into(),
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, NudgeRequest::read), request);
    for running in [true, false] {
        let answer = NudgeResponse { running };
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, NudgeResponse::read), answer);
    }
}
