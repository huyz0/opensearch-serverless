//! The count watch: the owner of a managed index tells a shard's writer the
//! per-shard document count at which to report. A Rust-only action: round
//! trips, every shorter cut, and the bounds.

use oss_transport::actions::watch::{WATCH_ACTION, WatchRequest, WatchResponse};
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

#[test]
fn the_action_is_named_under_the_ism_family() {
    assert_eq!(WATCH_ACTION, "internal:serverless/ism/watch");
}

#[test]
fn a_watch_and_its_answer_round_trip() {
    let request = WatchRequest {
        index: "logs-000001".into(),
        uuid: "u1".into(),
        shard: 3,
        threshold: 1_234_567_890_123,
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, WatchRequest::read), request);
    for held in [true, false] {
        let answer = WatchResponse { held };
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, WatchResponse::read), answer);
    }
}

#[test]
fn a_threshold_past_a_signed_long_and_a_negative_shard_are_refused() {
    let request = WatchRequest {
        index: "logs".into(),
        uuid: "u".into(),
        shard: 0,
        threshold: u64::MAX,
    };
    let mut buf = Vec::new();
    assert!(request.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    let bytes = encode(|out| {
        out.string("logs")?;
        out.string("u")?;
        out.vint(-1)?;
        out.vlong(1)
    });
    assert!(WatchRequest::read(&mut Input::new(&bytes)).is_err());
}
