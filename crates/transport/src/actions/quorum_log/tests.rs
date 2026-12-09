//! Codec tests of the quorum log actions (`#[cfg(test)]`): every message
//! round-trips, every status survives, every bound is refused on decode.

use super::*;
use crate::stream::TaskId;

const LIMIT: usize = 128 << 20;

fn bytes_of(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
    let mut bytes = Vec::new();
    write(&mut Output::new(&mut bytes, LIMIT)).unwrap();
    bytes
}

fn failures() -> Vec<LogFailure> {
    vec![
        LogFailure::Fenced {
            floor: Some(3),
            highest: None,
        },
        LogFailure::Fenced {
            floor: None,
            highest: Some(i64::MAX as u64),
        },
        LogFailure::WrongIncarnation,
        LogFailure::Gap { last: Some(9) },
        LogFailure::Gap { last: None },
        LogFailure::Mismatch,
        LogFailure::NotSealed,
        LogFailure::Trimmed { trim: 4 },
        LogFailure::BelowStart { start: 5 },
        LogFailure::TooLarge,
        LogFailure::Full,
        LogFailure::Invalid,
        LogFailure::Corrupt,
        LogFailure::Broken,
        LogFailure::Off,
        LogFailure::Starting,
    ]
}

fn run_request<'a>(frames: Vec<&'a [u8]>) -> RunRequest<'a> {
    RunRequest {
        parent: TaskId {
            task: Some(("n1".to_owned(), 7)),
        },
        writer: "node-a".to_owned(),
        epoch: 3,
        incarnation: [9; 16],
        start: 2,
        first: 10,
        lac: Some(9),
        trim: 4,
        frames,
    }
}

#[test]
fn every_request_round_trips() {
    let run = run_request(vec![b"one", b"", b"three"]);
    let bytes = bytes_of(|o| run.write(o));
    assert_eq!(RunRequest::read(&mut Input::new(&bytes)).unwrap(), run);

    let seal = SealRequest {
        parent: TaskId::default(),
        writer: "w".to_owned(),
        epoch: i64::MAX as u64,
    };
    let bytes = bytes_of(|o| seal.write(o));
    assert_eq!(SealRequest::read(&mut Input::new(&bytes)).unwrap(), seal);

    let inc = IncarnationRequest::default();
    let bytes = bytes_of(|o| inc.write(o));
    assert_eq!(
        IncarnationRequest::read(&mut Input::new(&bytes)).unwrap(),
        inc
    );

    for incarnation in [None, Some([1; 16])] {
        let read = LogReadRequest {
            parent: TaskId::default(),
            writer: "w".to_owned(),
            epoch: 2,
            incarnation,
            from: 5,
            to: 50,
            max_bytes: MAX_READ_BYTES as u32,
            headers: incarnation.is_some(),
        };
        let bytes = bytes_of(|o| read.write(o));
        assert_eq!(LogReadRequest::read(&mut Input::new(&bytes)).unwrap(), read);
    }
}

#[test]
fn every_answer_and_every_status_round_trips() {
    for failure in failures() {
        let run = RunResponse {
            through: Some(4),
            failure: Some(failure.clone()),
        };
        let bytes = bytes_of(|o| run.write(o));
        assert_eq!(RunResponse::read(&mut Input::new(&bytes)).unwrap(), run);
        let seal = SealResponse(Err(failure.clone()));
        let bytes = bytes_of(|o| seal.write(o));
        assert_eq!(SealResponse::read(&mut Input::new(&bytes)).unwrap(), seal);
        let inc = IncarnationResponse(Err(failure.clone()));
        let bytes = bytes_of(|o| inc.write(o));
        assert_eq!(
            IncarnationResponse::read(&mut Input::new(&bytes)).unwrap(),
            inc
        );
        let read = LogReadResponse(Err(failure));
        let bytes = bytes_of(|o| read.write(o));
        assert_eq!(
            LogReadResponse::read(&mut Input::new(&bytes)).unwrap(),
            read
        );
    }
    let codes: std::collections::BTreeSet<u8> = failures()
        .iter()
        .map(|f| bytes_of(|o| f.write(o))[0])
        .collect();
    assert_eq!(codes.len(), 14, "one code per failure kind");
    assert!(!codes.contains(&0));

    let ok = RunResponse::default();
    let bytes = bytes_of(|o| ok.write(o));
    assert_eq!(RunResponse::read(&mut Input::new(&bytes)).unwrap(), ok);
    let sealed = SealResponse(Ok(Sealed {
        last: Some(8),
        lac: Some(7),
        start: Some(1),
        trim: 2,
        incarnation: [3; 16],
    }));
    let bytes = bytes_of(|o| sealed.write(o));
    assert_eq!(SealResponse::read(&mut Input::new(&bytes)).unwrap(), sealed);
    let inc = IncarnationResponse(Ok([5; 16]));
    let bytes = bytes_of(|o| inc.write(o));
    assert_eq!(
        IncarnationResponse::read(&mut Input::new(&bytes)).unwrap(),
        inc
    );
    for end in [LogReadEnd::Done, LogReadEnd::Lacks(4), LogReadEnd::More(3)] {
        let read = LogReadResponse(Ok(LogRead {
            incarnation: [6; 16],
            entries: vec![(1, b"a"), (2, b"")],
            end,
        }));
        let bytes = bytes_of(|o| read.write(o));
        assert_eq!(
            LogReadResponse::read(&mut Input::new(&bytes)).unwrap(),
            read
        );
    }
}

#[test]
fn bounds_are_refused_on_decode() {
    let refused = |bytes: &[u8]| RunRequest::read(&mut Input::new(bytes)).is_err();
    // A writer name past its bound, and an empty one.
    let mut long = run_request(vec![b"x"]);
    long.writer = "w".repeat(MAX_WRITER_NAME + 1);
    assert!(
        long.write(&mut Output::new(&mut Vec::new(), LIMIT))
            .is_err()
    );
    let raw = |writer: &str, count: usize, each: &[u8], first: i64| {
        bytes_of(|o| {
            TaskId::default().write(o)?;
            o.string(writer)?;
            o.vlong(1)?;
            o.bytes(&[0; 16])?;
            o.vlong(0)?;
            if first < 0 {
                // A negative vlong, as a Java writer could send it.
                o.bytes(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1])?;
            } else {
                o.vlong(first)?;
            }
            o.bool(false)?;
            o.vlong(0)?;
            o.count(count)?;
            for _ in 0..count {
                o.bytes_reference(each)?;
            }
            Ok(())
        })
    };
    assert!(!refused(&raw("w", 1, b"x", 0)));
    assert!(refused(&raw(&"w".repeat(MAX_WRITER_NAME + 1), 1, b"x", 0)));
    assert!(refused(&raw("", 1, b"x", 0)));
    // Run count, run bytes, an empty run, a negative number, a last
    // ordinal past i64::MAX.
    assert!(refused(&raw("w", MAX_RUN_ENTRIES + 1, b"", 0)));
    let half = vec![0u8; MAX_RUN_BYTES / 2 + 1];
    assert!(refused(&raw("w", 2, &half, 0)));
    assert!(refused(&raw("w", 0, b"", 0)));
    assert!(refused(&raw("w", 1, b"x", -1)));
    assert!(!refused(&raw("w", 1, b"x", i64::MAX)));
    assert!(refused(&raw("w", 2, b"x", i64::MAX)));
    // Bytes left over, and a short incarnation.
    let mut trailing = raw("w", 1, b"x", 0);
    trailing.push(0);
    assert!(refused(&trailing));
    let short = bytes_of(|o| {
        TaskId::default().write(o)?;
        o.string("w")?;
        o.vlong(1)?;
        o.bytes(&[0; 15])
    });
    assert!(refused(&short));
    // A number past i64::MAX cannot be written.
    let mut far = run_request(vec![b"x"]);
    far.epoch = i64::MAX as u64 + 1;
    assert!(far.write(&mut Output::new(&mut Vec::new(), LIMIT)).is_err());
    // A read past its byte bound, either way.
    let mut read = LogReadRequest {
        writer: "w".to_owned(),
        max_bytes: MAX_READ_BYTES as u32 + 1,
        headers: false,
        ..LogReadRequest::default()
    };
    assert!(
        read.write(&mut Output::new(&mut Vec::new(), LIMIT))
            .is_err()
    );
    read.max_bytes = 0;
    let mut bytes = bytes_of(|o| read.write(o));
    bytes.pop();
    let mut over = bytes.clone();
    Output::new(&mut over, LIMIT)
        .vlong(MAX_READ_BYTES as i64 + 1)
        .unwrap();
    assert!(LogReadRequest::read(&mut Input::new(&over)).is_err());
    // An unknown status or read end.
    assert!(RunResponse::read(&mut Input::new(&[99])).is_err());
    assert!(
        LogReadResponse::read(&mut Input::new(&{
            let mut b = vec![0];
            b.extend_from_slice(&[0; 16]);
            b.extend_from_slice(&[0, 9]);
            b
        }))
        .is_err()
    );
    // A read answer past its entry bound.
    let many = LogReadResponse(Ok(LogRead {
        incarnation: [0; 16],
        entries: vec![(0, &b""[..]); MAX_READ_ENTRIES + 1],
        end: LogReadEnd::Done,
    }));
    assert!(
        many.write(&mut Output::new(&mut Vec::new(), LIMIT))
            .is_err()
    );
}

#[test]
fn the_largest_read_answer_fits_its_bound_and_a_transport_frame() {
    // The replica answers a whole frame alone, or entries filling the byte
    // bound with their overhead.
    let first = vec![1u8; MAX_FRAME];
    let each = MAX_READ_BYTES / MAX_READ_ENTRIES - READ_ENTRY_OVERHEAD;
    let rest = vec![2u8; each];
    let far = i64::MAX as u64;
    let answers = [
        vec![(far, &first[..])],
        (0..MAX_READ_ENTRIES as u64)
            .map(|i| (far.saturating_sub(i), &rest[..]))
            .collect::<Vec<_>>(),
    ];
    for entries in answers {
        let answer = LogReadResponse(Ok(LogRead {
            incarnation: [0; 16],
            entries,
            end: LogReadEnd::More(far),
        }));
        let bytes = bytes_of(|o| answer.write(o));
        assert!(bytes.len() <= MAX_READ_ANSWER_BYTES, "{}", bytes.len());
    }
    let frame = crate::server::DEFAULT_MAX_FRAME_BYTES;
    let run_bytes = bytes_of(|o| run_request(vec![&first[..]]).write(o));
    assert!(run_bytes.len() < frame);
}
