//! The document-count threshold messages: a shard's writer tells the owner of
//! a managed index that its shard's count reached the threshold. A Rust-only
//! action, so the checks are round trips, every shorter cut, and the bounds.

use oss_transport::actions::threshold::{THRESHOLD_ACTION, ThresholdRequest, ThresholdResponse};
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
    assert_eq!(THRESHOLD_ACTION, "internal:serverless/ism/threshold");
}

#[test]
fn a_request_and_its_answer_round_trip() {
    let request = ThresholdRequest {
        index: "logs-000001".into(),
        uuid: "u1".into(),
        shard: 3,
        docs: 1_234_567_890_123,
    };
    let bytes = encode(|out| request.write(out));
    assert_eq!(read_whole(&bytes, ThresholdRequest::read), request);
    for (settled, next) in [(true, 0), (false, 98_765)] {
        let answer = ThresholdResponse { settled, next };
        let bytes = encode(|out| answer.write(out));
        assert_eq!(read_whole(&bytes, ThresholdResponse::read), answer);
    }
}

#[test]
fn a_count_past_a_signed_long_and_a_negative_shard_are_refused() {
    let request = ThresholdRequest {
        index: "logs".into(),
        uuid: "u".into(),
        shard: 0,
        docs: u64::MAX,
    };
    let mut buf = Vec::new();
    assert!(request.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    // a negative shard number
    let bytes = encode(|out| {
        out.string("logs")?;
        out.string("u")?;
        out.vint(-1)?;
        out.vlong(1)
    });
    assert!(ThresholdRequest::read(&mut Input::new(&bytes)).is_err());
}
