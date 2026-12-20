use super::*;

fn round_trip(record: &Record<'_>) {
    let mut out = Vec::new();
    encode(&mut out, record);
    let head_bytes: [u8; FRAME_HEAD] = out[..FRAME_HEAD].try_into().unwrap();
    let (len, crc) = head(&head_bytes);
    let payload = &out[FRAME_HEAD..];
    assert_eq!(len, payload.len());
    assert_eq!(crc, crc32fast::hash(payload));
    assert_eq!(decode(payload).as_ref(), Some(record));
}

#[test]
fn every_record_round_trips() {
    let meta = WriterMeta {
        highest: Some(3),
        floor: None,
    };
    let epoch = EpochMeta {
        start: 2,
        last: 9,
        lac: Some(7),
        trim: 4,
    };
    round_trip(&Record::Header {
        incarnation: [7; 16],
        seq: 12,
    });
    round_trip(&Record::Snapshot(vec![
        WriterSnapshot {
            name: "n1",
            meta,
            forgot: Some(Forgot {
                through: 2,
                kept: vec![1],
            }),
            epochs: vec![(3, epoch)],
        },
        WriterSnapshot {
            name: "n2",
            meta,
            forgot: None,
            epochs: vec![],
        },
    ]));
    round_trip(&Record::Epoch { writer: "n1", meta });
    round_trip(&Record::Entry {
        writer: "n1",
        epoch: 3,
        ordinal: 9,
        start: 2,
        lac: None,
        trim: 0,
        bytes: b"frame",
    });
    round_trip(&Record::Raise {
        writer: "n1",
        epoch: 3,
        lac: Some(0),
        trim: 1,
    });
    round_trip(&Record::Forget {
        writer: "n1",
        forgot: Forgot {
            through: 6,
            kept: vec![3, 6],
        },
        epochs: vec![2, 4],
    });
    round_trip(&Record::Forget {
        writer: "n1",
        forgot: Forgot::default(),
        epochs: vec![],
    });
}

#[test]
fn a_snapshot_written_before_forgetting_decodes_with_nothing_forgotten() {
    let meta = WriterMeta {
        highest: Some(3),
        floor: Some(2),
    };
    let mut payload = vec![TAG_SNAPSHOT];
    put_u32(&mut payload, 1);
    put_str(&mut payload, "n1");
    put_writer(&mut payload, meta);
    put_u32(&mut payload, 0);
    assert_eq!(
        decode(&payload),
        Some(Record::Snapshot(vec![WriterSnapshot {
            name: "n1",
            meta,
            forgot: None,
            epochs: vec![],
        }]))
    );
}

#[test]
fn a_snapshot_with_nothing_forgotten_is_written_as_before() {
    let mut out = Vec::new();
    encode(
        &mut out,
        &Record::Snapshot(vec![WriterSnapshot {
            name: "n1",
            meta: WriterMeta::default(),
            forgot: None,
            epochs: vec![],
        }]),
    );
    assert_eq!(out[FRAME_HEAD], TAG_SNAPSHOT);
}

#[test]
fn the_entry_prefix_is_where_its_bytes_start() {
    let mut out = Vec::new();
    let entry = Record::Entry {
        writer: "node-7",
        epoch: 1,
        ordinal: 2,
        start: 0,
        lac: Some(1),
        trim: 1,
        bytes: b"xyz",
    };
    encode(&mut out, &entry);
    assert_eq!(&out[entry_prefix("node-7")..], b"xyz");
}

#[test]
fn a_payload_with_bytes_left_over_or_unknown_is_refused() {
    let mut out = Vec::new();
    encode(
        &mut out,
        &Record::Epoch {
            writer: "n",
            meta: WriterMeta::default(),
        },
    );
    let mut payload = out[FRAME_HEAD..].to_vec();
    payload.push(0);
    assert_eq!(decode(&payload), None);
    assert_eq!(decode(&[99]), None);
    assert_eq!(decode(&[]), None);
    let mut bad_magic = Vec::new();
    encode(
        &mut bad_magic,
        &Record::Header {
            incarnation: [0; 16],
            seq: 0,
        },
    );
    bad_magic[FRAME_HEAD + 1] ^= 1;
    assert_eq!(decode(&bad_magic[FRAME_HEAD..]), None);
}
