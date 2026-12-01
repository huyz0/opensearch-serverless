//! The plugin service's messages (docs/specs/plugin-system AC-9): what the
//! client reads from a peer it does not trust.

use oss_ext_grpc::wire::{
    CallRequest, CallResponse, WireError, encode_call, encode_call_response,
    encode_describe_response, frame, parse_call_request, parse_call_response,
    parse_describe_response, unframe,
};

#[test]
fn a_response_round_trips_and_an_unknown_field_is_skipped() {
    let m = encode_call_response(2, b"out", b"why");
    assert_eq!(
        parse_call_response(&m, 16),
        Ok(CallResponse {
            status: 2,
            output: b"out",
            detail: b"why"
        })
    );
    let mut with_extra = m.clone();
    with_extra.extend_from_slice(&[9 << 3, 7]); // field 9, varint 7
    with_extra.extend_from_slice(&[10 << 3 | 2, 1, b'x']); // field 10, one byte
    assert!(parse_call_response(&with_extra, 16).is_ok());
    // An empty message is a success with no output.
    assert_eq!(
        parse_call_response(&[], 0),
        Ok(CallResponse {
            status: 0,
            output: b"",
            detail: b""
        })
    );
}

#[test]
fn a_response_that_breaks_the_contract_is_refused() {
    let ok = encode_call_response(0, b"abc", b"");
    assert!(
        parse_call_response(&ok, 2).is_err(),
        "output over the ceiling"
    );
    assert!(parse_call_response(&ok, 3).is_ok(), "output at the ceiling");
    for bad in [
        vec![0x08],                               // a tag with no value
        vec![0x08, 0x80],                         // a varint that never ends
        vec![0x12, 0x05, 1, 2],                   // a length past the message
        vec![0x08, 1, 0x08, 2],                   // status twice
        vec![0x0a, 0x00],                         // status as a length-delimited field
        vec![0x0d, 0, 0, 0, 0],                   // a 32-bit field
        vec![0x08, 0xff, 0xff, 0xff, 0xff, 0x7f], // a status over 32 bits
        vec![0x80; 11],                           // a tag over 10 bytes
    ] {
        assert!(parse_call_response(&bad, 16).is_err(), "{bad:?}");
    }
}

#[test]
fn a_frame_is_one_uncompressed_message_of_exactly_its_length() {
    let f = frame(b"hello");
    assert_eq!(unframe(&f, 5), Ok(&b"hello"[..]));
    assert_eq!(unframe(&f, 4), Err(WireError("message over its bound")));
    assert!(unframe(&f[..4], 9).is_err(), "short header");
    assert!(unframe(&f[..8], 9).is_err(), "body shorter than its length");
    let mut longer = f.clone();
    longer.push(0);
    assert!(unframe(&longer, 9).is_err(), "bytes after the message");
    let mut compressed = f.clone();
    compressed[0] = 1;
    assert!(unframe(&compressed, 9).is_err());
}

#[test]
fn the_request_carries_the_point_the_input_and_the_ceiling() {
    let m = encode_call("rest", b"in", 300);
    assert_eq!(&m[..6], &[0x0a, 4, b'r', b'e', b's', b't']);
    assert_eq!(&m[6..10], &[0x12, 2, b'i', b'n']);
    assert_eq!(&m[10..], &[0x18, 0xac, 0x02]);
}

#[test]
fn a_describe_answer_is_the_manifest_within_its_bound() {
    let m = encode_describe_response(b"{}");
    assert_eq!(parse_describe_response(&m), Ok(&b"{}"[..]));
    assert!(parse_describe_response(&[]).is_err(), "no manifest");
    let big = encode_describe_response(&vec![b'x'; 16 * 1024 + 1]);
    assert!(parse_describe_response(&big).is_err());
    let edge = encode_describe_response(&vec![b'x'; 16 * 1024]);
    assert!(parse_describe_response(&edge).is_ok());
}

#[test]
fn a_value_over_127_is_written_with_its_continuation_bit() {
    assert_eq!(&encode_call("", b"", 200)[4..], &[0x18, 0xc8, 0x01]);
    assert_eq!(&encode_call("", b"", 127)[4..], &[0x18, 0x7f]);
}

#[test]
fn unknown_fields_are_skipped_without_eating_the_known_ones_after_them() {
    // Field 9 as a varint of 300, field 10 as three bytes that look like a status tag, then status 2 and output "o".
    let m = [
        vec![9 << 3, 0xac, 0x02],
        vec![10 << 3 | 2, 3, 0x08, 0x05, 0x08],
        encode_call_response(2, b"o", b""),
    ]
    .concat();
    assert_eq!(
        parse_call_response(&m, 8),
        Ok(CallResponse {
            status: 2,
            output: b"o",
            detail: b""
        })
    );
}

#[test]
fn a_varint_may_use_all_64_bits_and_no_more() {
    let max = [vec![9 << 3], vec![0xff; 9], vec![0x01]].concat();
    assert!(parse_call_response(&max, 0).is_ok(), "u64::MAX");
    let over = [vec![9 << 3], vec![0xff; 9], vec![0x02]].concat();
    assert!(parse_call_response(&over, 0).is_err(), "65 bits");
}

#[test]
fn a_known_field_twice_or_mistyped_is_refused_in_every_message() {
    let twice = |field: u8| vec![field << 3 | 2, 0, field << 3 | 2, 0];
    for field in [2, 3] {
        assert!(
            parse_call_response(&twice(field), 8).is_err(),
            "response field {field}"
        );
    }
    assert!(
        parse_call_response(&[2 << 3, 1], 8).is_err(),
        "output as a varint"
    );
    assert!(
        parse_describe_response(&twice(1)).is_err(),
        "manifest twice"
    );
    assert!(
        parse_describe_response(&[1 << 3, 1]).is_err(),
        "manifest as a varint"
    );
    // Each request field twice, with a point present, so only the repeat can be the fault.
    let with_point = |rest: &[u8]| [&[1 << 3 | 2, 1, b'p'][..], rest].concat();
    assert!(parse_call_request(&with_point(&[]), 8).is_ok());
    assert!(
        parse_call_request(&with_point(&[1 << 3 | 2, 1, b'q']), 8).is_err(),
        "point twice"
    );
    assert!(
        parse_call_request(&with_point(&twice(2)), 8).is_err(),
        "input twice"
    );
    assert!(
        parse_call_request(&with_point(&[3 << 3, 1, 3 << 3, 1]), 8).is_err(),
        "max_out twice"
    );
    assert!(
        parse_call_request(&with_point(&[3 << 3 | 2, 0]), 8).is_err(),
        "max_out as bytes"
    );
}

#[test]
fn a_request_round_trips_within_its_input_bound() {
    let m = encode_call("rest", b"abc", 300);
    assert_eq!(
        parse_call_request(&m, 3),
        Ok(CallRequest {
            point: "rest",
            input: b"abc",
            max_out: 300
        })
    );
    assert!(parse_call_request(&m, 2).is_err(), "input over its bound");
    assert!(parse_call_request(&[2 << 3 | 2, 0], 8).is_err(), "no point");
    assert!(
        parse_call_request(&[1 << 3 | 2, 1, 0xff], 8).is_err(),
        "point not UTF-8"
    );
}
