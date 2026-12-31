//! The seal a slot move asks of a shard's holder. A Rust-only action, so
//! the checks are round trips and every shorter cut.

use oss_transport::actions::slot_seal::{SEAL_ACTION, SealRequest, SealResponse};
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
fn the_action_is_named_under_the_slot_moves_family() {
    assert_eq!(SEAL_ACTION, "internal:serverless/slot_moves/seal");
}

#[test]
fn a_seal_request_round_trips_both_ways() {
    for sealed in [true, false] {
        let request = SealRequest {
            parent: TaskId::default(),
            shard: ShardRef {
                index_name: "tenant-42_x".to_owned(),
                index_uuid: "u1".to_owned(),
                shard: 3,
            },
            sealed,
        };
        let bytes = encode(|out| request.write(out));
        assert_eq!(read_whole(&bytes, SealRequest::read), request);
    }
}

#[test]
fn a_seal_answer_round_trips_done_and_refused() {
    for answer in [
        SealResponse::Done,
        SealResponse::Refused {
            reason: "not open here".to_owned(),
            holder: None,
        },
        SealResponse::Refused {
            reason: "held elsewhere".to_owned(),
            holder: Some("nb".to_owned()),
        },
    ] {
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, SealResponse::read), answer);
    }
}
