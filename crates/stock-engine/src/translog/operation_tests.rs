//! Operation frames: round trips, damage, and every format 6.0 to 3.10 wrote.

use super::*;

fn ops() -> Vec<Operation> {
    vec![
        Operation::Index(IndexOp {
            id: "\u{e9}\u{20ac}\u{1f600}".into(),
            source: br#"{"f":"a"}"#.to_vec(),
            routing: Some("r".into()),
            version: 1,
            auto_generated_id_timestamp: 1_700_000_000_000,
            seq_no: 1,
            primary_term: 1,
        }),
        Operation::Delete(DeleteOp {
            id: "1".into(),
            routing: None,
            version: 2,
            seq_no: 2,
            primary_term: 3,
        }),
        Operation::NoOp(NoOp {
            seq_no: 4,
            primary_term: 1,
            reason: "why".into(),
        }),
    ]
}

fn body(frame: &[u8]) -> &[u8] {
    &frame[4..]
}

#[test]
fn each_operation_round_trips_and_its_size_counts_body_and_checksum() {
    for op in ops() {
        let mut out = Vec::new();
        op.write_frame(&mut out).unwrap();
        let size = i32::from_be_bytes(out[..4].try_into().unwrap());
        assert_eq!(usize::try_from(size).unwrap(), out.len() - 4);
        assert_eq!(Operation::read_frame("f", body(&out)).unwrap(), op);
    }
    assert_eq!(ops()[0].seq_no(), 1);
    assert_eq!(ops()[1].primary_term(), 3);
    assert_eq!(ops()[2].seq_no(), 4);
    assert_eq!(ops()[2].primary_term(), 1);
}

#[test]
fn a_flipped_bit_a_short_frame_or_leftover_bytes_are_refused() {
    let mut out = Vec::new();
    ops()[0].write_frame(&mut out).unwrap();
    let frame = body(&out).to_vec();
    for at in 0..frame.len() {
        let mut bad = frame.clone();
        bad[at] ^= 0x40;
        assert!(Operation::read_frame("f", &bad).is_err(), "flip at {at}");
    }
    assert!(Operation::read_frame("f", &[1, 2, 3]).is_err());
    // A valid checksum over a body with a byte to spare.
    let mut extra = frame[..frame.len() - 4].to_vec();
    extra.push(0);
    let crc = crc32fast::hash(&extra);
    extra.extend_from_slice(&crc.to_be_bytes());
    assert!(Operation::read_frame("f", &extra).is_err());
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut f = body.to_vec();
    f.extend_from_slice(&crc32fast::hash(body).to_be_bytes());
    f
}

fn body_of(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    buf
}

#[test]
fn older_formats_read_with_their_extra_fields() {
    // Index format 8 (6.0): type, parent and version type.
    let index6 = body_of(|o| {
        o.byte(TYPE_CREATE)?;
        o.vint(8)?;
        o.string("id")?;
        o.string("_doc")?;
        o.bytes_reference(b"{}")?;
        o.optional_string(None)?;
        o.optional_string(Some("parent"))?;
        o.long(5)?;
        o.byte(0)?;
        o.long(-1)?;
        o.long(9)?;
        o.long(2)
    });
    let Operation::Index(op) = Operation::read_frame("f", &framed(&index6)).unwrap() else {
        panic!("not an index")
    };
    assert_eq!(
        (op.id.as_str(), op.version, op.seq_no, op.primary_term),
        ("id", 5, 9, 2)
    );
    // Delete format 4 (6.0): type, uid and version type, no routing.
    let delete6 = body_of(|o| {
        o.byte(TYPE_DELETE)?;
        o.vint(4)?;
        o.string("_doc")?;
        o.string("id")?;
        o.string("_id")?;
        o.bytes_reference(b"\x01id")?;
        o.long(3)?;
        o.byte(0)?;
        o.long(7)?;
        o.long(1)
    });
    let Operation::Delete(op) = Operation::read_frame("f", &framed(&delete6)).unwrap() else {
        panic!("not a delete")
    };
    assert_eq!(
        (op.id.as_str(), op.version, op.seq_no, op.routing),
        ("id", 3, 7, None)
    );
    // Delete format 7 (3.8): no routing yet.
    let delete7 = body_of(|o| {
        o.byte(TYPE_DELETE)?;
        o.vint(7)?;
        o.string("id")?;
        o.long(3)?;
        o.long(7)?;
        o.long(1)
    });
    assert!(Operation::read_frame("f", &framed(&delete7)).is_ok());
}

#[test]
fn unknown_types_and_formats_are_refused() {
    for b in [
        body_of(|o| o.byte(9)),
        body_of(|o| {
            o.byte(TYPE_INDEX)?;
            o.vint(7)
        }),
        body_of(|o| {
            o.byte(TYPE_INDEX)?;
            o.vint(12)
        }),
        body_of(|o| {
            o.byte(TYPE_DELETE)?;
            o.vint(3)
        }),
        body_of(|o| {
            o.byte(TYPE_DELETE)?;
            o.vint(9)
        }),
    ] {
        assert!(
            Operation::read_frame("f", &framed(&b))
                .unwrap_err()
                .is_corruption()
        );
    }
}

#[test]
fn each_format_boundary_reads_only_the_fields_it_wrote() {
    // Index format 9 (no parent): type and version type, no parent.
    let index9 = body_of(|o| {
        o.byte(TYPE_INDEX)?;
        o.vint(9)?;
        o.string("id")?;
        o.string("_doc")?;
        o.bytes_reference(b"{}")?;
        o.optional_string(None)?;
        o.long(5)?;
        o.byte(0)?;
        o.long(-1)?;
        o.long(9)?;
        o.long(2)
    });
    // Index format 10 (no version type): type only.
    let index10 = body_of(|o| {
        o.byte(TYPE_INDEX)?;
        o.vint(10)?;
        o.string("id")?;
        o.string("_doc")?;
        o.bytes_reference(b"{}")?;
        o.optional_string(Some("r"))?;
        o.long(5)?;
        o.long(-1)?;
        o.long(9)?;
        o.long(2)
    });
    for (body, routing) in [(index9, None), (index10, Some("r"))] {
        let Operation::Index(op) = Operation::read_frame("f", &framed(&body)).unwrap() else {
            panic!("not an index")
        };
        assert_eq!(
            (
                op.version,
                op.seq_no,
                op.primary_term,
                op.routing.as_deref()
            ),
            (5, 9, 2, routing)
        );
    }
    // Delete format 6 (no version type): type and uid, no version type.
    let delete6 = body_of(|o| {
        o.byte(TYPE_DELETE)?;
        o.vint(6)?;
        o.string("_doc")?;
        o.string("id")?;
        o.string("_id")?;
        o.bytes_reference(b"\x01id")?;
        o.long(3)?;
        o.long(7)?;
        o.long(1)
    });
    let Operation::Delete(op) = Operation::read_frame("f", &framed(&delete6)).unwrap() else {
        panic!("not a delete")
    };
    assert_eq!((op.version, op.seq_no, op.primary_term), (3, 7, 1));
}

#[test]
fn an_operation_past_the_bound_is_refused_and_leaves_nothing_behind() {
    let mut out = b"kept".to_vec();
    let err = ops()[0].write_frame_within(&mut out, 10).unwrap_err();
    assert!(matches!(err, TranslogError::Refused(_)), "{err}");
    assert_eq!(out, b"kept");
}
