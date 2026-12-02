//! The held-shards messages: a reader names the shards it has open to their
//! new writer, which answers with the commits it last published. A
//! Rust-only action, so the checks are round trips, every shorter cut, and
//! the bound.

use oss_transport::actions::held::{
    HELD_ACTION, HeldRequest, HeldResponse, MAX_HELD_SHARDS, Place,
};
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
        readers: Vec::new(),
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, HeldRequest::read), request);
    let answer = HeldResponse {
        commits: vec![Some(b"commit-0".to_vec()), None],
        places: Vec::new(),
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
        readers: Vec::new(),
    };
    let bytes = encode(|out| request.write(out));
    assert!(HeldRequest::read(&mut Input::new(&bytes)).is_err());
    let answer = HeldResponse {
        commits: vec![None; MAX_HELD_SHARDS + 1],
        places: Vec::new(),
    };
    let bytes = encode(|out| answer.write(out));
    assert!(HeldResponse::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn an_answer_says_where_each_shard_is_after_its_commits() {
    let bare = HeldResponse {
        commits: vec![Some(b"commit-0".to_vec()), None, None],
        places: Vec::new(),
    };
    let without = encode(|out| bare.write(out));
    let with = HeldResponse {
        places: vec![Place::Held, Place::Moved("writer-9".into()), Place::Unknown],
        ..bare.clone()
    };
    let bytes = encode(|out| with.write(out));
    // The places follow the bytes an answer without them is.
    assert_eq!(&bytes[..without.len()], &without[..]);
    for cut in 0..bytes.len() {
        let read = HeldResponse::read(&mut Input::new(&bytes[..cut]));
        if cut == without.len() {
            // A writer that does not say: it reads as no places.
            assert_eq!(read.unwrap(), bare);
        } else {
            assert!(read.is_err(), "a cut at {cut} reads");
        }
    }
    let mut input = Input::new(&bytes);
    assert_eq!(HeldResponse::read(&mut input).unwrap(), with);
    assert_eq!(input.remaining(), 0);
}

#[test]
fn places_that_do_not_line_up_or_an_unknown_place_are_refused() {
    let answer = HeldResponse {
        commits: vec![None, None],
        places: vec![Place::Held],
    };
    let mut buf = Vec::new();
    assert!(answer.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    let mut bytes = encode(|out| {
        HeldResponse {
            commits: vec![None],
            places: Vec::new(),
        }
        .write(out)
    });
    bytes.push(3);
    assert!(HeldResponse::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn a_request_names_other_readers_after_its_flag() {
    let bare = HeldRequest {
        from: "writer-2".into(),
        shards: vec![shard(4)],
        commits: false,
        readers: Vec::new(),
    };
    let without = encode(|out| bare.write(out));
    let with = HeldRequest {
        readers: vec!["reader-5".into(), "reader-6".into()],
        ..bare.clone()
    };
    let bytes = encode(|out| with.write(out));
    assert_eq!(&bytes[..without.len()], &without[..]);
    for cut in 0..bytes.len() {
        let read = HeldRequest::read(&mut Input::new(&bytes[..cut]));
        if cut == without.len() {
            assert_eq!(read.unwrap(), bare, "a sender that names none");
        } else {
            assert!(read.is_err(), "a cut at {cut} reads");
        }
    }
    let mut input = Input::new(&bytes);
    assert_eq!(HeldRequest::read(&mut input).unwrap(), with);
    assert_eq!(input.remaining(), 0);
}

#[test]
fn more_readers_than_the_bound_are_refused_both_ways() {
    let over = HeldRequest {
        from: "w".into(),
        shards: vec![shard(0)],
        commits: false,
        readers: vec!["r".into(); MAX_HELD_SHARDS + 1],
    };
    let mut buf = Vec::new();
    assert!(over.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    let mut bytes = encode(|out| {
        HeldRequest {
            readers: Vec::new(),
            ..over.clone()
        }
        .write(out)
    });
    bytes.extend(encode(|out| {
        out.count(MAX_HELD_SHARDS + 1)?;
        (0..=MAX_HELD_SHARDS).try_for_each(|_| out.string("r"))
    }));
    assert!(HeldRequest::read(&mut Input::new(&bytes)).is_err());
}
