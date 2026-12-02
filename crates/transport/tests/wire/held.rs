//! The held-shards messages: a reader names the shards it has open to their
//! new writer, which answers with the commits it last published. A
//! Rust-only action, so the checks are round trips, every shorter cut, and
//! the bound.

use oss_transport::actions::held::{HELD_ACTION, HeldRequest, HeldResponse, MAX_HELD_SHARDS};
use oss_transport::actions::tail::ShardRef;
use oss_transport::error::WireError;
use oss_transport::stream::{Input, Output};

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

fn shard(n: i32) -> ShardRef {
    ShardRef {
        index_name: "logs".into(),
        index_uuid: "u1".into(),
        shard: n,
    }
}

#[test]
fn the_action_is_named_under_the_commit_family() {
    assert_eq!(HELD_ACTION, "internal:serverless/commit/held");
}

#[test]
fn a_held_request_and_its_answer_round_trip() {
    let request = HeldRequest {
        from: "reader-3".into(),
        shards: vec![shard(0), shard(7)],
        commits: true,
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, HeldRequest::read), request);
    let answer = HeldResponse {
        commits: vec![Some(b"commit-0".to_vec()), None],
    };
    let bytes = encode(|out| answer.write(out));
    assert_eq!(read_whole(&bytes, HeldResponse::read), answer);
}

#[test]
fn more_shards_than_the_bound_are_refused_both_ways() {
    let request = HeldRequest {
        from: "r".into(),
        shards: (0..=i32::try_from(MAX_HELD_SHARDS).unwrap())
            .map(shard)
            .collect(),
        commits: false,
    };
    let bytes = encode(|out| request.write(out));
    assert!(HeldRequest::read(&mut Input::new(&bytes)).is_err());
    let answer = HeldResponse {
        commits: vec![None; MAX_HELD_SHARDS + 1],
    };
    let bytes = encode(|out| answer.write(out));
    assert!(HeldResponse::read(&mut Input::new(&bytes)).is_err());
}
