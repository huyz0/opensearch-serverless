//! The placement messages: a writer handing a busy shard on asks the new
//! owner to prepare it first. A Rust-only action, so the checks are round
//! trips and every shorter cut.

use oss_transport::actions::placement::{PREPARE_ACTION, PrepareRequest, PrepareResponse};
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
fn the_action_is_named_under_the_placement_family() {
    assert_eq!(PREPARE_ACTION, "internal:serverless/placement/prepare");
}

#[test]
fn a_prepare_request_round_trips() {
    let request = PrepareRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: "logs".into(),
            index_uuid: "u1".into(),
            shard: 3,
        },
        from: "node-1".into(),
        term: 7,
        generation: 42,
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, PrepareRequest::read), request);
}

#[test]
fn a_prepare_answer_round_trips_accepted_and_refused() {
    for answer in [
        PrepareResponse {
            ephemeral_id: Some("e-2".into()),
            refused: None,
        },
        PrepareResponse {
            ephemeral_id: None,
            refused: Some("no room for a standby".into()),
        },
    ] {
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, PrepareResponse::read), answer);
    }
}

#[test]
fn a_term_that_is_not_positive_is_refused_on_read() {
    let mut request = PrepareRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: "logs".into(),
            index_uuid: "u1".into(),
            shard: 0,
        },
        from: "node-1".into(),
        term: 1,
        generation: 1,
    };
    request.term = 0;
    let bytes = encode(|out| request.write(out));
    assert!(PrepareRequest::read(&mut Input::new(&bytes)).is_err());
}
