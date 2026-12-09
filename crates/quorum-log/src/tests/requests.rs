//! AC-1, AC-2, AC-3: what each request accepts and refuses.

use super::*;

#[test]
fn appends_in_order_are_read_back_after_a_seal() {
    let (_d, r) = fresh();
    for o in 0..5 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!(
        (sealed.last, sealed.lac, sealed.incarnation),
        (Some(4), Some(3), r.incarnation())
    );
    let (entries, end) = read(&r, "w", 1, 0, 4).unwrap();
    assert_eq!(end, ReadEnd::Done);
    assert_eq!(
        entries,
        (0..5).map(|o| (o, frame(1, o))).collect::<Vec<_>>()
    );
}

#[test]
fn a_retry_is_success_other_bytes_mismatch_and_a_skip_is_a_gap() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    let ops = d.ops();
    put(&r, "w", 1, 0, 1).unwrap();
    assert_eq!(d.ops(), ops, "an identical retry writes nothing");
    assert_eq!(
        put_with(&r, "w", 1, 0, 1, Some(0), 0, b"other"),
        Err(Refusal::Mismatch)
    );
    let same_len = frame(1, 9);
    assert_eq!(same_len.len(), frame(1, 1).len());
    assert_eq!(
        put_with(&r, "w", 1, 0, 1, Some(0), 0, &same_len),
        Err(Refusal::Mismatch)
    );
    assert_eq!(put(&r, "w", 1, 0, 3), Err(Refusal::Gap { last: Some(1) }));
}

#[test]
fn an_empty_epoch_takes_only_its_start_and_a_run_continues_across_fragments() {
    let (_d, r) = fresh();
    assert_eq!(put(&r, "w", 1, 0, 1), Err(Refusal::Gap { last: None }));
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    // A new fragment starting at 2: this replica stays in it and goes on.
    put(&r, "w", 1, 2, 2).unwrap();
    put(&r, "w", 1, 2, 3).unwrap();
    // A replacement seeded with the tail from the trim point 5.
    put_with(&r, "w", 2, 5, 5, Some(4), 5, &frame(2, 5)).unwrap();
    put_with(&r, "w", 2, 5, 6, Some(4), 5, &frame(2, 6)).unwrap();
    assert_eq!(r.seal("w", 2).unwrap().last, Some(6));
}

#[test]
fn fenced_invalid_and_wrong_incarnation_change_nothing() {
    let (_d, r) = fresh();
    put(&r, "w", 2, 0, 0).unwrap();
    assert_eq!(
        put(&r, "w", 1, 0, 0),
        Err(Refusal::Fenced {
            floor: None,
            highest: Some(2)
        })
    );
    assert_eq!(
        put_with(&r, "w", 2, 0, 1, Some(1), 0, b"x"),
        Err(Refusal::Invalid)
    );
    assert_eq!(
        put_with(&r, "w", 2, 0, 1, Some(0), 2, b"x"),
        Err(Refusal::Invalid)
    );
    assert_eq!(
        put_with(&r, "", 2, 0, 1, Some(0), 0, b"x"),
        Err(Refusal::Invalid)
    );
    let wrong = Append {
        writer: "w",
        epoch: 2,
        incarnation: [0; 16],
        start: 0,
        ordinal: 1,
        lac: Some(0),
        trim: 1,
        bytes: b"x",
    };
    assert_eq!(r.append(&wrong), Err(Refusal::WrongIncarnation));
    r.seal("w", 2).unwrap();
    assert_eq!(
        put(&r, "w", 2, 0, 1),
        Err(Refusal::Fenced {
            floor: Some(2),
            highest: Some(2)
        })
    );
    let sealed = r.seal("w", 2).unwrap();
    assert_eq!(
        (sealed.last, sealed.lac),
        (Some(0), None),
        "no refused request moved lac, trim or the run"
    );
    put(&r, "w", 3, 0, 0).unwrap();
}

#[test]
fn a_seal_never_lowers_the_floor_and_answers_a_fully_trimmed_epoch() {
    let (_d, r) = fresh();
    for o in 0..3 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    put_with(&r, "w", 1, 0, 3, Some(2), 3, &frame(1, 3)).unwrap();
    r.seal("w", 5).unwrap();
    r.seal("w", 1).unwrap();
    assert_eq!(
        put(&r, "w", 4, 0, 0),
        Err(Refusal::Fenced {
            floor: Some(5),
            highest: Some(1)
        })
    );
    assert_eq!(r.seal("w", 1).unwrap().last, Some(3));
    assert_eq!(read(&r, "w", 1, 1, 3), Err(Refusal::Trimmed { trim: 3 }));
    assert_eq!(r.seal("w", 9).unwrap().last, None);
}

#[test]
fn a_seal_is_taken_for_new_writers_past_the_append_bound() {
    let (_d, r) = fresh();
    for i in 0..crate::MAX_WRITERS {
        put(&r, &format!("w{i}"), 1, 0, 0).unwrap();
    }
    assert_eq!(put(&r, "late", 1, 0, 0), Err(Refusal::Full));
    r.seal("late", 1).unwrap();
    assert_eq!(
        put(&r, "late", 1, 0, 0),
        Err(Refusal::Fenced {
            floor: Some(1),
            highest: None
        })
    );
}

#[test]
fn recover_and_read_need_a_seal_and_recover_is_contiguous() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    assert_eq!(
        recover(&r, "w", 1, 0, 2, &frame(1, 2)),
        Err(Refusal::NotSealed)
    );
    assert_eq!(read(&r, "w", 1, 0, 1), Err(Refusal::NotSealed));
    r.seal("w", 1).unwrap();
    assert_eq!(
        recover(&r, "w", 1, 0, 3, &frame(1, 3)),
        Err(Refusal::Gap { last: Some(1) })
    );
    recover(&r, "w", 1, 0, 1, &frame(1, 1)).unwrap();
    assert_eq!(recover(&r, "w", 1, 0, 1, b"other"), Err(Refusal::Mismatch));
    recover(&r, "w", 1, 0, 2, &frame(1, 2)).unwrap();
    recover(&r, "w", 1, 0, 3, &frame(1, 3)).unwrap();
    assert_eq!(r.seal("w", 1).unwrap().last, Some(3));
}

#[test]
fn recover_into_an_epoch_never_held_starts_at_its_start() {
    let (_d, r) = fresh();
    r.seal("w", 1).unwrap();
    assert_eq!(
        recover(&r, "w", 1, 4, 5, &frame(1, 5)),
        Err(Refusal::Gap { last: None })
    );
    recover(&r, "w", 1, 4, 4, &frame(1, 4)).unwrap();
    recover(&r, "w", 1, 4, 5, &frame(1, 5)).unwrap();
    // Below this replica's run but past its trim: not held, so never
    // counted as held.
    assert_eq!(
        recover(&r, "w", 1, 2, 3, &frame(1, 3)),
        Err(Refusal::BelowStart { start: 4 })
    );
    let (entries, end) = read(&r, "w", 1, 4, 9).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(end, ReadEnd::Lacks(6));
}

#[test]
fn recover_below_trim_is_refused() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put_with(&r, "w", 1, 0, 1, Some(0), 1, &frame(1, 1)).unwrap();
    r.seal("w", 1).unwrap();
    assert_eq!(
        recover(&r, "w", 1, 0, 0, &frame(1, 0)),
        Err(Refusal::Trimmed { trim: 1 })
    );
}

#[test]
fn a_read_stops_at_to_at_max_bytes_and_at_the_first_hole() {
    let (_d, r) = fresh();
    for o in 0..4 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    r.seal("w", 1).unwrap();
    assert_eq!(read(&r, "w", 1, 1, 2).unwrap().1, ReadEnd::Done);
    assert_eq!(read(&r, "w", 1, 2, 10).unwrap().1, ReadEnd::Lacks(4));
    let mut buf = Vec::new();
    let one = frame(1, 0).len();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 3,
        max_bytes: one.saturating_add(1),
        headers: false,
    };
    let answer = r.read(&range, &mut buf).unwrap();
    assert_eq!((answer.entries.len(), answer.end), (1, ReadEnd::More(1)));
    let tiny = ReadRange {
        max_bytes: 0,
        ..range
    };
    assert_eq!(
        r.read(&tiny, &mut buf).unwrap().entries.len(),
        1,
        "at least one entry"
    );
    assert_eq!(read(&r, "x", 1, 0, 1), Err(Refusal::NotSealed));
    r.seal("x", 1).unwrap();
    assert_eq!(read(&r, "x", 1, 0, 1).unwrap(), (vec![], ReadEnd::Lacks(0)));
}

#[test]
fn a_live_read_serves_an_open_epoch() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    let mut buf = Vec::new();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 0,
        max_bytes: usize::MAX,
        headers: false,
    };
    let answer = r.read_live(&range, &mut buf).unwrap();
    assert_eq!(&buf[answer.entries[0].1.clone()], frame(1, 0).as_slice());
}

/// An entry shaped as the node log's: a 9-byte prefix whose last four
/// bytes give the header's length, the header, then a body.
fn shaped(header_len: i32, header: &[u8], body: &[u8]) -> Vec<u8> {
    let mut e = vec![0xAB, 0xCD, 0xEF, 0x01, 3];
    e.extend_from_slice(&header_len.to_be_bytes());
    e.extend_from_slice(header);
    e.extend_from_slice(body);
    e
}

#[test]
fn a_headers_read_answers_each_entrys_prefix_and_header_within_max_bytes() {
    let (_d, r) = fresh();
    let entries = [
        shaped(3, b"hdr", &[7; 100]),
        shaped(3, b"two", &[8; 100]),
        shaped(3, b"thr", &[9; 100]),
        // Shorter than its prefix, a negative length, a length past the
        // entry: answered whole.
        b"short".to_vec(),
        shaped(-1, b"", &[1; 20]),
        shaped(1_000, b"x", &[2; 5]),
    ];
    for (o, e) in entries.iter().enumerate() {
        put_with(&r, "w", 1, 0, o as u64, None, 0, e).unwrap();
    }
    r.seal("w", 1).unwrap();
    let mut buf = Vec::new();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 5,
        max_bytes: usize::MAX,
        headers: true,
    };
    let answer = r.read(&range, &mut buf).unwrap();
    assert_eq!(answer.end, ReadEnd::Done);
    let got: Vec<&[u8]> = answer
        .entries
        .iter()
        .map(|(_, at)| &buf[at.clone()])
        .collect();
    assert_eq!(got[0], &entries[0][..12]);
    assert_eq!(got[1], &entries[1][..12]);
    assert_eq!(got[2], &entries[2][..12]);
    assert_eq!(got[3], entries[3].as_slice());
    assert_eq!(got[4], entries[4].as_slice());
    assert_eq!(got[5], entries[5].as_slice());
    // max_bytes counts the bytes answered, with each entry's overhead.
    let two = ReadRange {
        max_bytes: 2 * (12 + crate::READ_ENTRY_OVERHEAD),
        ..range
    };
    let answer = r.read(&two, &mut buf).unwrap();
    assert_eq!((answer.entries.len(), answer.end), (2, ReadEnd::More(2)));
    // The first entry is answered whatever the bound.
    let none = ReadRange {
        max_bytes: 0,
        ..range
    };
    assert_eq!(r.read(&none, &mut buf).unwrap().entries.len(), 1);
}

#[test]
fn a_headers_read_stops_after_a_whole_reads_worth_of_entries_read_from_disk() {
    let (_d, r) = fresh();
    // Five entries of 5 MiB: three, 15 MiB, fit a whole read's bound on
    // bytes read from disk, though their headers are tiny.
    let big = shaped(3, b"hdr", &vec![0; 5 << 20]);
    for o in 0..5 {
        put_with(&r, "w", 1, 0, o, None, 0, &big).unwrap();
    }
    r.seal("w", 1).unwrap();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 4,
        max_bytes: usize::MAX,
        headers: true,
    };
    let answer = r.read(&range, &mut Vec::new()).unwrap();
    assert_eq!((answer.entries.len(), answer.end), (3, ReadEnd::More(3)));
}

#[test]
fn an_append_below_trim_is_success_and_below_start_is_refused() {
    let (_d, r) = fresh();
    for o in 0..4 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    put_with(&r, "w", 1, 0, 3, Some(2), 2, &frame(1, 3)).unwrap();
    put_with(&r, "w", 1, 0, 0, None, 0, b"anything").unwrap();
    r.seal("w", 1).unwrap();
    assert_eq!(read(&r, "w", 1, 1, 3), Err(Refusal::Trimmed { trim: 2 }));

    let (_d, r) = fresh();
    put(&r, "w", 1, 10, 10).unwrap();
    assert_eq!(
        put(&r, "w", 1, 0, 5),
        Err(Refusal::BelowStart { start: 10 })
    );
    r.seal("w", 1).unwrap();
    assert_eq!(
        recover(&r, "w", 1, 0, 5, &frame(1, 5)),
        Err(Refusal::BelowStart { start: 10 })
    );
}

#[test]
fn numbers_past_the_wire_range_are_refused() {
    let (d, r) = fresh();
    let past = crate::MAX_NUMBER.saturating_add(1);
    assert_eq!(r.seal("w", u64::MAX), Err(Refusal::Invalid));
    assert_eq!(r.seal("w", past), Err(Refusal::Invalid));
    assert_eq!(put(&r, "w", u64::MAX, 0, 0), Err(Refusal::Invalid));
    assert_eq!(put(&r, "w", past, 0, 0), Err(Refusal::Invalid));
    assert_eq!(put(&r, "w", 1, u64::MAX, u64::MAX), Err(Refusal::Invalid));
    assert_eq!(put(&r, "w", 1, past, past), Err(Refusal::Invalid));
    assert_eq!(
        put_with(&r, "w", 1, past, 0, None, 0, b"x"),
        Err(Refusal::Invalid)
    );
    r.seal("w", crate::MAX_NUMBER).unwrap();
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert!(matches!(
        put(&r, "w", crate::MAX_NUMBER, 0, 0),
        Err(Refusal::Fenced { .. })
    ));
}

#[test]
fn seal_only_writers_leave_room_for_appending_writers() {
    let (_d, r) = fresh();
    for i in 0..crate::MAX_WRITERS {
        r.seal(&format!("s{i}"), 1).unwrap();
    }
    put(&r, "w", 1, 0, 0).unwrap();
}

#[test]
fn a_read_returns_at_most_the_read_bound() {
    let (_d, r) = fresh();
    let big = vec![1u8; crate::MAX_FRAME];
    for o in 0..4u64 {
        put_with(&r, "w", 1, 0, o, o.checked_sub(1), 0, &big).unwrap();
    }
    r.seal("w", 1).unwrap();
    let mut buf = Vec::new();
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 3,
        max_bytes: usize::MAX,
        headers: false,
    };
    let answer = r.read(&range, &mut buf).unwrap();
    // The first entry alone may reach MAX_FRAME; the next would pass the bound.
    assert_eq!(answer.entries.len(), 1);
    assert_eq!(answer.end, ReadEnd::More(1));
    assert!(buf.len() <= crate::MAX_READ_BYTES);
}

#[test]
fn a_read_returns_at_most_the_entry_bound_and_counts_overhead() {
    let (_d, r) = fresh();
    let n = crate::MAX_READ_ENTRIES.saturating_add(3) as u64;
    let frames: Vec<&[u8]> = vec![b"e"; n as usize];
    for chunk in 0..n.div_ceil(crate::MAX_RUN_ENTRIES as u64) {
        let first = chunk.saturating_mul(crate::MAX_RUN_ENTRIES as u64);
        let end = first.saturating_add(crate::MAX_RUN_ENTRIES as u64).min(n);
        let run = crate::Run {
            writer: "w",
            epoch: 1,
            incarnation: r.incarnation(),
            start: 0,
            first,
            lac: first.checked_sub(1),
            trim: 0,
            frames: frames.get(first as usize..end as usize).unwrap(),
        };
        assert_eq!(r.append_run(&run).refusal, None);
    }
    r.seal("w", 1).unwrap();
    let mut buf = Vec::new();
    let mut range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: n.saturating_sub(1),
        max_bytes: usize::MAX,
        headers: false,
    };
    let answer = r.read(&range, &mut buf).unwrap();
    assert_eq!(answer.entries.len(), crate::MAX_READ_ENTRIES);
    assert_eq!(answer.end, ReadEnd::More(crate::MAX_READ_ENTRIES as u64));
    // Three one-byte entries with their overhead pass a bound of two.
    range.max_bytes = crate::READ_ENTRY_OVERHEAD
        .saturating_add(1)
        .saturating_mul(2);
    let answer = r.read(&range, &mut buf).unwrap();
    assert_eq!(answer.entries.len(), 2);
}

#[test]
fn a_frame_past_the_bound_is_too_large() {
    let (_d, r) = fresh();
    let big = vec![0u8; crate::MAX_FRAME + 1];
    assert_eq!(
        put_with(&r, "w", 1, 0, 0, None, 0, &big),
        Err(Refusal::TooLarge)
    );
}
