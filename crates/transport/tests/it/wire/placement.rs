//! The placement messages: a writer handing a busy shard on asks the new
//! owner to prepare it first, and tells it once the head is handed over. A Rust-only action, so the checks are round
//! trips and every shorter cut.

use oss_transport::actions::placement::{
    HANDED_ACTION, HandedRequest, HandedResponse, MAX_PREPARE_READERS, PREPARE_ACTION,
    PrepareRequest, PrepareResponse,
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
fn the_action_is_named_under_the_placement_family() {
    assert_eq!(PREPARE_ACTION, "internal:serverless/placement/prepare");
    assert_eq!(HANDED_ACTION, "internal:serverless/placement/handed");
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
        readers: Vec::new(),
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

fn request(term: i64, generation: i64) -> PrepareRequest {
    PrepareRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: "logs".into(),
            index_uuid: "u1".into(),
            shard: 0,
        },
        from: "node-1".into(),
        term,
        generation,
        readers: Vec::new(),
    }
}

#[test]
fn a_prepare_request_carries_its_readers_after_the_generation() {
    let mut with = request(7, 42);
    with.readers = vec!["node-2".into(), "node-3".into()];
    let bytes = encode(|out| with.write(out));
    let without = encode(|out| request(7, 42).write(out));
    // The readers follow the bytes a prepare without them is.
    assert_eq!(&bytes[..without.len()], &without[..]);
    for cut in 0..bytes.len() {
        let read = PrepareRequest::read(&mut Input::new(&bytes[..cut]));
        if cut == without.len() {
            // A node that wrote no readers: it reads as none.
            assert_eq!(read.unwrap(), request(7, 42));
        } else {
            assert!(read.is_err(), "a cut at {cut} reads");
        }
    }
    let mut input = Input::new(&bytes);
    assert_eq!(PrepareRequest::read(&mut input).unwrap(), with);
    assert_eq!(input.remaining(), 0);
}

#[test]
fn more_readers_than_a_prepare_carries_are_refused_both_ways() {
    let mut over = request(1, 0);
    over.readers = vec!["n".into(); MAX_PREPARE_READERS + 1];
    let mut buf = Vec::new();
    assert!(over.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    let mut bytes = encode(|out| request(1, 0).write(out));
    bytes.extend(encode(|out| {
        out.count(MAX_PREPARE_READERS + 1)?;
        (0..=MAX_PREPARE_READERS).try_for_each(|_| out.string("n"))
    }));
    assert!(PrepareRequest::read(&mut Input::new(&bytes)).is_err());
    let mut at = request(1, 0);
    at.readers = vec!["n".into(); MAX_PREPARE_READERS];
    let bytes = encode(|out| at.write(out));
    assert_eq!(read_whole_from(&bytes), at);
}

fn read_whole_from(bytes: &[u8]) -> PrepareRequest {
    let mut input = Input::new(bytes);
    let read = PrepareRequest::read(&mut input).unwrap();
    assert_eq!(input.remaining(), 0);
    read
}

#[test]
fn the_first_term_and_generation_zero_round_trip() {
    let first = request(1, 0);
    let bytes = encode(|out| first.write(out));
    assert_eq!(read_whole(&bytes, PrepareRequest::read), first);
}

#[test]
fn a_term_that_is_not_positive_is_refused_on_read() {
    let bytes = encode(|out| request(0, 1).write(out));
    assert!(PrepareRequest::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn a_negative_generation_is_refused_on_read() {
    // Generation 0 is the last byte; -1 as a vlong is nine 0xff and a 1.
    let mut bytes = encode(|out| request(1, 0).write(out));
    assert_eq!(bytes.pop(), Some(0));
    bytes.extend_from_slice(&[0xff; 9]);
    bytes.push(1);
    let err = PrepareRequest::read(&mut Input::new(&bytes)).expect_err("negative");
    assert!(format!("{err}").contains("not negative"), "{err}");
}

#[test]
fn an_answer_with_both_an_id_and_a_refusal_neither_or_an_empty_id_is_refused() {
    for (id, refused) in [
        (Some("e-2"), Some("no room")),
        (None, None),
        (Some(""), None),
    ] {
        let bytes = encode(|out| {
            out.optional_string(id)?;
            out.optional_string(refused)
        });
        assert!(
            PrepareResponse::read(&mut Input::new(&bytes)).is_err(),
            "{id:?} {refused:?}"
        );
    }
}

fn handed(head: &[u8], generation: i64) -> HandedRequest {
    HandedRequest {
        parent: TaskId::default(),
        shard: ShardRef {
            index_name: "logs".into(),
            index_uuid: "u1".into(),
            shard: 3,
        },
        from: "node-1".into(),
        head: head.to_vec(),
        generation,
    }
}

#[test]
fn a_handed_word_and_its_answer_round_trip_with_a_generation_known_or_not() {
    for generation in [-1, 0, 42, i64::MAX] {
        let request = handed(b"a head", generation);
        let bytes = encode(|out| request.write(out));
        assert_eq!(read_whole(&bytes, HandedRequest::read), request);
    }
    for opened in [true, false] {
        let answer = HandedResponse { opened };
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, HandedResponse::read), answer);
    }
}

#[test]
fn a_handed_word_with_an_empty_head_or_a_generation_below_minus_one_is_refused() {
    for (head, generation, why) in [(&b""[..], 1, "not empty"), (&b"h"[..], -2, "-1 or more")] {
        let bytes = encode(|out| handed(head, generation).write(out));
        let err = HandedRequest::read(&mut Input::new(&bytes)).expect_err("refused");
        assert!(format!("{err}").contains(why), "{err}");
    }
}
