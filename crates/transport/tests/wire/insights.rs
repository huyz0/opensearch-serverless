//! The insights call: its own layout, and round trips.

use oss_transport::actions::insights::{
    INSIGHTS_ACTION, InsightsRequest, InsightsResponse, MAX_SIZE,
};
use oss_transport::error::WireError;
use oss_transport::stream::{Input, Output};

fn encode(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 8 << 20)).unwrap();
    buf
}

fn request(size: u32) -> InsightsRequest {
    InsightsRequest {
        metric: "latency".into(),
        size,
        tenant: "acme".into(),
        opaque_id: String::new(),
        trace_id: "0af7651916cd43dd8448eb211c80319c".into(),
    }
}

#[test]
fn the_action_is_in_the_serverless_namespace() {
    assert_eq!(INSIGHTS_ACTION, "internal:serverless/insights/call");
}

#[test]
fn a_request_round_trips_and_refuses_every_cut() {
    let r = request(25);
    let bytes = encode(|o| r.write(o));
    // Without the trailing trace id the request is an earlier build's, which
    // is read with no trace id; every other cut is refused.
    let earlier = bytes.len() - 1 - r.trace_id.len();
    for cut in 0..bytes.len() {
        let read = InsightsRequest::read(&mut Input::new(&bytes[..cut]));
        if cut == earlier {
            assert_eq!(read.unwrap().trace_id, "");
        } else {
            assert!(read.is_err(), "cut {cut}");
        }
    }
    assert_eq!(InsightsRequest::read(&mut Input::new(&bytes)).unwrap(), r);
}

#[test]
fn a_size_outside_one_to_the_cap_is_refused() {
    for size in [0, MAX_SIZE + 1] {
        let bytes = encode(|o| request(size).write(o));
        assert!(
            InsightsRequest::read(&mut Input::new(&bytes)).is_err(),
            "{size}"
        );
    }
    let bytes = encode(|o| request(MAX_SIZE).write(o));
    assert!(InsightsRequest::read(&mut Input::new(&bytes)).is_ok());
}

#[test]
fn an_answer_is_a_status_and_a_body_and_refuses_every_cut_and_a_bad_status() {
    let answer = InsightsResponse {
        status: 200,
        body: r#"{"top_queries":[]}"#.into(),
    };
    let bytes = encode(|o| answer.write(o));
    for cut in 0..bytes.len() {
        assert!(
            InsightsResponse::read(&mut Input::new(&bytes[..cut])).is_err(),
            "cut {cut}"
        );
    }
    assert_eq!(
        InsightsResponse::read(&mut Input::new(&bytes)).unwrap(),
        answer
    );
    let bad = encode(|o| {
        InsightsResponse {
            status: 99,
            body: String::new(),
        }
        .write(o)
    });
    assert!(InsightsResponse::read(&mut Input::new(&bad)).is_err());
    let huge = InsightsResponse {
        status: 200,
        body: "x".repeat((4 << 20) + 1),
    };
    assert!(
        huge.write(&mut Output::new(&mut Vec::new(), 8 << 20))
            .is_err()
    );
}

#[test]
fn an_answer_body_past_the_cap_is_refused_on_read_too() {
    let mut bytes = Vec::new();
    {
        let mut out = Output::new(&mut bytes, 16 << 20);
        out.vint(200).unwrap();
        out.string(&"x".repeat((4 << 20) + 1)).unwrap();
    }
    assert!(InsightsResponse::read(&mut Input::new(&bytes)).is_err());
}
