use super::*;

fn round_request(r: &Request) -> Request {
    let mut wire = Vec::new();
    write_request(&mut wire, r).unwrap();
    read_request(&mut wire.as_slice()).unwrap()
}

fn round_response(r: &Response) -> Response {
    let mut wire = Vec::new();
    write_response(&mut wire, r).unwrap();
    read_response(&mut wire.as_slice()).unwrap()
}

#[test]
fn each_request_and_response_survives_the_wire() {
    for r in [
        Request::Hello(VERSION),
        Request::Load("/tmp/m/model.pt".into()),
        Request::Forward(vec![
            ("input_ids".into(), vec![2, 7, -3]),
            ("mask".into(), vec![1]),
        ]),
    ] {
        assert_eq!(round_request(&r), r);
    }
    for r in [
        Response::Hello(VERSION),
        Response::Ok,
        Response::Err("no such file".into()),
        Response::Outputs(vec![
            Out {
                name: String::new(),
                group: 0,
                shape: vec![2],
                data: Data::I64(vec![0, 1]),
            },
            Out {
                name: "logits".into(),
                group: 1,
                shape: vec![1, 2],
                data: Data::F32(vec![0.5, -1.25]),
            },
        ]),
    ] {
        assert_eq!(round_response(&r), r);
    }
}

#[test]
fn the_wire_form_is_pinned() {
    let mut wire = Vec::new();
    write_request(&mut wire, &Request::Hello(1)).unwrap();
    assert_eq!(wire, [0, 0, 0, 5, 1, 0, 0, 0, 1]);
    wire.clear();
    write_response(&mut wire, &Response::Ok).unwrap();
    assert_eq!(wire, [0, 0, 0, 1, 0x82]);
    wire.clear();
    write_request(&mut wire, &Request::Forward(vec![("a".into(), vec![1])])).unwrap();
    assert_eq!(
        wire,
        [
            0, 0, 0, 22, 3, 0, 0, 0, 1, 0, 0, 0, 1, b'a', 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1
        ]
    );
}

#[test]
fn a_frame_past_its_bound_is_refused_before_it_is_read() {
    // A length of 64 MiB + 1 with no payload behind it: refused on the length alone.
    let wire = ((64u32 << 20) + 1).to_be_bytes();
    assert!(matches!(
        read_request(&mut wire.as_slice()),
        Err(ProtoError::Bad("a frame is empty or past the bound"))
    ));
    assert!(matches!(
        read_response(&mut [0u8, 0, 0, 0].as_slice()),
        Err(ProtoError::Bad(_))
    ));
}

#[test]
fn counts_and_lengths_that_the_frame_cannot_back_are_refused() {
    let frame = |payload: &[u8]| {
        let mut w = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
        w.extend_from_slice(payload);
        w
    };
    // 17 tensors, one past the bound.
    let wire = frame(&[3, 0, 0, 0, 17]);
    assert!(matches!(
        read_request(&mut wire.as_slice()),
        Err(ProtoError::Bad("a count is past its bound"))
    ));
    // One input that claims 1,000 values and carries none.
    let wire = frame(&[3, 0, 0, 0, 1, 0, 0, 0, 1, b'a', 0, 0, 3, 232]);
    assert!(matches!(
        read_request(&mut wire.as_slice()),
        Err(ProtoError::Bad("a frame ends early"))
    ));
    // An output of 9 dimensions.
    let mut p = vec![0x84, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9];
    p.extend(std::iter::repeat_n(0, 40));
    assert!(matches!(
        read_response(&mut frame(&p).as_slice()),
        Err(ProtoError::Bad("a count is past its bound"))
    ));
    // An unknown tag, trailing bytes, an empty input, a text that is not UTF-8.
    assert!(read_request(&mut frame(&[99]).as_slice()).is_err());
    assert!(read_request(&mut frame(&[1, 0, 0, 0, 1, 7]).as_slice()).is_err());
    assert!(
        read_request(&mut frame(&[3, 0, 0, 0, 1, 0, 0, 0, 1, b'a', 0, 0, 0, 0]).as_slice())
            .is_err()
    );
    assert!(read_request(&mut frame(&[2, 0, 0, 0, 1, 0xff]).as_slice()).is_err());
    // A stream that ends inside the length or the payload.
    assert!(matches!(
        read_request(&mut [0u8, 0].as_slice()),
        Err(ProtoError::Io(_))
    ));
    assert!(matches!(
        read_request(&mut [0u8, 0, 0, 9, 1].as_slice()),
        Err(ProtoError::Io(_))
    ));
}

#[test]
fn what_the_writer_would_send_past_a_bound_is_refused() {
    let mut sink = Vec::new();
    let too_many = (0..=MAX_TENSORS)
        .map(|i| (i.to_string(), vec![1]))
        .collect();
    assert!(write_request(&mut sink, &Request::Forward(too_many)).is_err());
    assert!(write_request(&mut sink, &Request::Forward(vec![("a".into(), vec![])])).is_err());
    assert!(write_request(&mut sink, &Request::Load("x".repeat(MAX_TEXT + 1))).is_err());
    let flat = Out {
        name: String::new(),
        group: 0,
        shape: vec![0; MAX_DIMS + 1],
        data: Data::I64(vec![]),
    };
    assert!(write_response(&mut sink, &Response::Outputs(vec![flat])).is_err());
    let long = Out {
        name: String::new(),
        group: 0,
        shape: vec![1],
        data: Data::F32(vec![0.0; MAX_OUTPUT_ELEMENTS + 1]),
    };
    assert!(write_response(&mut sink, &Response::Outputs(vec![long])).is_err());
}

#[test]
fn a_long_error_message_is_cut_on_a_character_edge() {
    let text = "é".repeat(MAX_TEXT);
    match round_response(&Response::Err(text)) {
        Response::Err(cut) => assert!(cut.len() <= MAX_TEXT && cut.chars().all(|c| c == 'é')),
        other => panic!("{other:?}"),
    }
}
