use super::*;

const MAX: usize = 1 << 20;

fn index() -> Operation {
    Operation::Index(IndexOp {
        id: "1".into(),
        source: br#"{"a":1}"#.to_vec(),
        routing: Some("r".into()),
        version: 1,
        auto_generated_id_timestamp: -1,
        seq_no: 0,
        primary_term: 1,
    })
}

fn all() -> Vec<Operation> {
    vec![
        index(),
        Operation::Delete(DeleteOp {
            id: "1".into(),
            version: 2,
            seq_no: 1,
            primary_term: 1,
            routing: None,
        }),
        Operation::NoOp(NoOp {
            seq_no: 2,
            primary_term: 1,
            reason: "filling gaps".into(),
        }),
    ]
}

fn framed(ops: &[Operation]) -> Vec<u8> {
    let mut buf = Vec::new();
    Operation::write_framed(ops, &mut Output::new(&mut buf, MAX)).unwrap();
    buf
}

#[test]
fn every_kind_round_trips_bare_and_framed() {
    let ops = all();
    let mut buf = Vec::new();
    Operation::write_array(&ops, &mut Output::new(&mut buf, MAX)).unwrap();
    let mut input = Input::new(&buf);
    assert_eq!(Operation::read_array(&mut input).unwrap(), ops);
    assert_eq!(input.remaining(), 0);

    let buf = framed(&ops);
    let mut input = Input::new(&buf);
    assert_eq!(Operation::read_framed(&mut input).unwrap(), ops);
    assert_eq!(input.remaining(), 0);
    assert_eq!(
        ops.iter().map(Operation::seq_no).collect::<Vec<_>>(),
        [0, 1, 2]
    );
}

#[test]
fn a_frame_with_a_bad_checksum_is_refused() {
    let mut buf = framed(&[index()]);
    let last = buf.len() - 1;
    buf[last] ^= 1;
    let err = Operation::read_framed(&mut Input::new(&buf)).unwrap_err();
    assert_eq!(err, Error::malformed(WHAT, "checksum verification failed"));
}

#[test]
fn a_frame_too_small_or_too_many_frames_are_refused() {
    // One operation of size 3.
    let buf = [0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 0];
    let err = Operation::read_framed(&mut Input::new(&buf)).unwrap_err();
    assert_eq!(
        err,
        Error::malformed(WHAT, "operation size must be at least 4")
    );
    let buf = [0, 0, 0, 9, 0, 0, 0, 4];
    let err = Operation::read_framed(&mut Input::new(&buf)).unwrap_err();
    assert_eq!(err, Error::malformed(WHAT, "more operations than bytes"));
    let buf = [0xff, 0xff, 0xff, 0xff];
    let err = Operation::read_framed(&mut Input::new(&buf)).unwrap_err();
    assert_eq!(err, Error::malformed(WHAT, "negative operation count"));
}

#[test]
fn an_operation_shorter_than_its_frame_is_refused() {
    // A no-op body with a trailing byte, checksummed.
    let mut body = Vec::new();
    Operation::NoOp(NoOp {
        seq_no: 0,
        primary_term: 1,
        reason: String::new(),
    })
    .write(&mut Output::new(&mut body, MAX))
    .unwrap();
    body.push(0);
    let mut buf = vec![0, 0, 0, 1];
    buf.extend_from_slice(&i32::try_from(body.len() + 4).unwrap().to_be_bytes());
    buf.extend_from_slice(&body);
    buf.extend_from_slice(&crc32fast::hash(&body).to_be_bytes());
    assert!(matches!(
        Operation::read_framed(&mut Input::new(&buf)),
        Err(Error::Wire(_))
    ));
}

#[test]
fn retired_and_unknown_types_and_old_formats_are_refused_by_name() {
    let refuse = |bytes: &[u8]| Operation::read(&mut Input::new(bytes)).unwrap_err();
    assert_eq!(refuse(&[1]), Error::unsupported(WHAT, "CREATE"));
    assert_eq!(refuse(&[9]), Error::unsupported(WHAT, "9"));
    assert_eq!(
        refuse(&[2, 10]),
        Error::unsupported("an index operation format", "10")
    );
    assert_eq!(
        refuse(&[3, 7]),
        Error::unsupported("a delete operation format", "7")
    );
}
