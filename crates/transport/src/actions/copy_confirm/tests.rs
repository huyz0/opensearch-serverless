//! The copy confirmation's wire tests; compiled only under `#[cfg(test)]`
//! from the parent module.

use super::*;

fn bytes_of(write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>) -> Vec<u8> {
    let mut bytes = Vec::new();
    write(&mut Output::new(&mut bytes, 1 << 20)).unwrap();
    bytes
}

fn file(i: usize, key_len: usize) -> CopyFile {
    let mut key = format!("segments/i#uuid#7/t=3/b{i}-");
    key.extend(std::iter::repeat_n('k', key_len.saturating_sub(key.len())));
    CopyFile {
        key,
        offset: u64::MAX >> 1,
        len: u64::MAX >> 1,
    }
}

fn request(files: Vec<CopyFile>) -> CopyConfirmRequest {
    CopyConfirmRequest {
        parent: TaskId::default(),
        index_uuid: "u".repeat(MAX_CONFIRM_UUID_BYTES),
        index_name: Some("n".repeat(MAX_CONFIRM_NAME_BYTES)),
        shard: u32::MAX,
        term: u64::MAX >> 1,
        generation: u64::MAX >> 1,
        base: Some((u64::MAX >> 1, u64::MAX >> 1)),
        files,
        release: false,
        deadline_millis: Some(u64::MAX >> 1),
        bulk: true,
        sources: Vec::new(),
        claim: false,
    }
}

/// A request's header and its file count, then `rest` written after.
fn forged(
    uuid: &str,
    shard: i64,
    flags: i64,
    count: i32,
    rest: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
) -> Vec<u8> {
    bytes_of(|out| {
        TaskId::default().write(out)?;
        out.string(uuid)?;
        out.vlong(shard)?;
        out.vlong(0)?;
        out.vlong(0)?;
        out.vlong(flags)?;
        out.vint(count)?;
        rest(out)
    })
}

fn reads(bytes: &[u8]) -> Result<CopyConfirmRequest, WireError> {
    CopyConfirmRequest::read(&mut Input::new(bytes))
}

// docs/specs/ebs-copy-confirm AC-1
#[test]
fn a_split_commit_fits_its_peer_calls_and_round_trips() {
    for (count, key_len) in [(1000, 30), (300, MAX_CONFIRM_KEY_BYTES), (1, 1)] {
        let files: Vec<CopyFile> = (0..count).map(|i| file(i, key_len)).collect();
        let batches = split_files(files.clone());
        assert_eq!(batches.concat(), files, "in order, nothing lost");
        for batch in batches {
            assert!(!batch.is_empty() && batch.len() <= MAX_CONFIRM_FILES);
            let request = request(batch);
            let bytes = bytes_of(|out| request.write(out));
            assert!(
                bytes.len() <= 64 << 10,
                "{} bytes for {key_len}-byte keys",
                bytes.len()
            );
            assert_eq!(reads(&bytes).unwrap(), request);
        }
    }
    assert_eq!(
        split_files((0..600).map(|i| file(i, 10)).collect()).len(),
        3,
        "by count"
    );
    assert_eq!(
        split_files((0..120).map(|i| file(i, MAX_CONFIRM_KEY_BYTES)).collect()).len(),
        3,
        "by bytes: 59 keys of 1 KiB a request"
    );
    assert!(split_files(Vec::new()).is_empty());
}

// docs/specs/ebs-copy-confirm AC-1
#[test]
fn bad_requests_are_refused_written_or_read() {
    let mut sink = Vec::new();
    let mut out = Output::new(&mut sink, 1 << 20);
    let over = request((0..=MAX_CONFIRM_FILES).map(|i| file(i, 10)).collect());
    assert!(matches!(
        over.write(&mut out),
        Err(WireError::TooLarge { .. })
    ));
    let long_key = request(vec![file(0, MAX_CONFIRM_KEY_BYTES + 1)]);
    assert!(matches!(
        long_key.write(&mut out),
        Err(WireError::TooLarge { .. })
    ));
    let long_uuid = CopyConfirmRequest {
        index_uuid: "u".repeat(MAX_CONFIRM_UUID_BYTES + 1),
        ..request(Vec::new())
    };
    assert!(matches!(
        long_uuid.write(&mut out),
        Err(WireError::TooLarge { .. })
    ));
    let huge = CopyConfirmRequest {
        term: u64::MAX,
        ..request(Vec::new())
    };
    assert!(huge.write(&mut out).is_err());

    let no_files = |_: &mut Output<'_>| Ok(());
    assert!(reads(&forged("u", 0, 0, 0, no_files)).is_ok());
    let over = forged("u", 0, FLAG_OVER, 0, no_files);
    assert!(reads(&over).is_err(), "the base flag without its base");
    let whole = CopyConfirmRequest {
        base: None,
        ..request(Vec::new())
    };
    assert_eq!(reads(&bytes_of(|out| whole.write(out))).unwrap(), whole);
    assert!(matches!(
        reads(&forged("u", 0, 0, 257, no_files)),
        Err(WireError::TooLarge { .. })
    ));
    let uuid = "u".repeat(MAX_CONFIRM_UUID_BYTES + 1);
    assert!(matches!(
        reads(&forged(&uuid, 0, 0, 0, no_files)),
        Err(WireError::TooLarge { .. })
    ));
    assert!(
        reads(&forged("u", i64::from(u32::MAX) + 1, 0, 0, no_files)).is_err(),
        "a shard past 32 bits"
    );
    assert!(
        matches!(
            reads(&forged("u", 0, 32, 0, no_files)),
            Err(WireError::Malformed { .. })
        ),
        "an unknown flag"
    );
    let named = |name: &str| {
        bytes_of(|out| {
            TaskId::default().write(out)?;
            out.string("u")?;
            for value in [0, 0, 0, FLAG_NAMED] {
                out.vlong(value)?;
            }
            out.string(name)?;
            out.vint(0)
        })
    };
    assert_eq!(
        reads(&named("logs")).unwrap().index_name.as_deref(),
        Some("logs")
    );
    let mut cut = named("logs");
    cut.truncate(cut.len() - 4);
    assert!(reads(&cut).is_err(), "the name flag with its name cut off");
    assert!(
        matches!(reads(&named("")), Err(WireError::Malformed { .. })),
        "an empty name read"
    );
    assert!(
        matches!(
            reads(&named(&"n".repeat(MAX_CONFIRM_NAME_BYTES + 1))),
            Err(WireError::TooLarge { .. })
        ),
        "a long name read"
    );
    for (name, refused) in [
        ("n".repeat(MAX_CONFIRM_NAME_BYTES + 1), "too large"),
        (String::new(), "empty"),
    ] {
        let bad = CopyConfirmRequest {
            index_name: Some(name),
            ..request(Vec::new())
        };
        let err = bad.write(&mut Output::new(&mut Vec::new(), 1 << 20));
        assert!(
            matches!(
                (refused, err),
                ("too large", Err(WireError::TooLarge { .. }))
                    | ("empty", Err(WireError::Malformed { .. }))
            ),
            "{refused}"
        );
    }
    for (name, base) in [
        (None, None),
        (None, Some((3, 4))),
        (Some("logs"), Some((3, 4))),
    ] {
        let request = CopyConfirmRequest {
            index_name: name.map(str::to_owned),
            base,
            ..request(Vec::new())
        };
        let mut bytes = Vec::new();
        request
            .write(&mut Output::new(&mut bytes, 1 << 20))
            .unwrap();
        assert_eq!(reads(&bytes).unwrap(), request, "{name:?} {base:?}");
    }
    assert!(
        reads(&forged("u", 0, 0, -1, no_files)).is_err(),
        "a negative count"
    );
    let key = "k".repeat(MAX_CONFIRM_KEY_BYTES + 1);
    let long = forged("u", 0, 0, 1, |out| {
        out.string(&key)?;
        out.vlong(0)?;
        out.vlong(0)
    });
    assert!(matches!(reads(&long), Err(WireError::TooLarge { .. })));
    let mut trailing = bytes_of(|out| request(vec![file(0, 10)]).write(out));
    trailing.push(0);
    assert!(reads(&trailing).is_err());
}

// docs/specs/ebs-disk-weights AC-10
#[test]
fn a_release_round_trips_and_carries_no_base_and_no_files() {
    let release = CopyConfirmRequest {
        base: None,
        release: true,
        ..request(Vec::new())
    };
    assert_eq!(reads(&bytes_of(|out| release.write(out))).unwrap(), release);
    let no_files = |_: &mut Output<'_>| Ok(());
    let read = reads(&forged("u", 0, FLAG_RELEASE, 0, no_files)).unwrap();
    assert!(read.release && read.base.is_none() && read.files.is_empty());
    for bad in [
        CopyConfirmRequest {
            release: true,
            ..request(Vec::new())
        },
        CopyConfirmRequest {
            base: None,
            release: true,
            ..request(vec![file(0, 10)])
        },
    ] {
        assert!(
            matches!(
                bad.write(&mut Output::new(&mut Vec::new(), 1 << 20)),
                Err(WireError::Malformed { .. })
            ),
            "{bad:?}"
        );
    }
    let over = bytes_of(|out| {
        TaskId::default().write(out)?;
        out.string("u")?;
        for value in [0, 0, 0, FLAG_RELEASE | FLAG_OVER, 3, 4] {
            out.vlong(value)?;
        }
        out.vint(0)
    });
    assert!(
        matches!(reads(&over), Err(WireError::Malformed { .. })),
        "a release with a base"
    );
    let with_file = forged("u", 0, FLAG_RELEASE, 1, |out| {
        out.string("k")?;
        out.vlong(0)?;
        out.vlong(1)
    });
    assert!(
        matches!(reads(&with_file), Err(WireError::Malformed { .. })),
        "a release with a file"
    );
}

// docs/specs/ebs-copy-confirm AC-1
#[test]
fn each_answer_round_trips_and_unknown_ones_are_refused() {
    let mut answers = vec![CopyConfirmResponse::Confirmed {
        ephemeral_id: "e1".to_owned(),
    }];
    answers.extend(Refusal::ALL.into_iter().map(CopyConfirmResponse::Refused));
    for answer in answers {
        let bytes = bytes_of(|out| answer.write(out));
        assert_eq!(
            CopyConfirmResponse::read(&mut Input::new(&bytes)).unwrap(),
            answer
        );
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(CopyConfirmResponse::read(&mut Input::new(&trailing)).is_err());
    }
    assert_eq!(
        Refusal::ALL.map(Refusal::code),
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        "codes are pinned"
    );
    for bad in [[2u8, 0], [REFUSED, 11]] {
        assert!(
            CopyConfirmResponse::read(&mut Input::new(&bad)).is_err(),
            "{bad:?}"
        );
    }
}

// docs/specs/ebs-recopy-time AC-2
#[test]
fn a_deadline_and_the_bulk_mark_round_trip_and_are_left_out_when_unset() {
    let mut plain = request(Vec::new());
    plain.deadline_millis = None;
    plain.bulk = false;
    let plain_bytes = bytes_of(|out| plain.write(out));
    let read = reads(&plain_bytes).unwrap();
    assert_eq!((read.deadline_millis, read.bulk), (None, false));
    let marked = CopyConfirmRequest {
        deadline_millis: Some(2_500),
        bulk: true,
        ..plain.clone()
    };
    let marked_bytes = bytes_of(|out| marked.write(out));
    assert_eq!(reads(&marked_bytes).unwrap(), marked);
    // An unset deadline and mark write no byte: an older holder reads
    // such a request as before.
    assert!(marked_bytes.len() > plain_bytes.len());
    let bulk_only = CopyConfirmRequest {
        bulk: true,
        ..plain.clone()
    };
    assert_eq!(
        bytes_of(|out| bulk_only.write(out)).len(),
        plain_bytes.len()
    );
}

// docs/specs/metadata-on-state AC-51
#[test]
fn a_claim_round_trips_and_is_never_a_release() {
    let plain = request(vec![file(1, 8)]);
    let claim = CopyConfirmRequest {
        claim: true,
        ..plain.clone()
    };
    let claim_bytes = bytes_of(|out| claim.write(out));
    assert_eq!(reads(&claim_bytes).unwrap(), claim);
    // An unset claim changes no byte: an older holder reads such a request
    // as before.
    let plain_bytes = bytes_of(|out| plain.write(out));
    assert_eq!(claim_bytes.len(), plain_bytes.len());
    assert!(!reads(&plain_bytes).unwrap().claim);
    let release = CopyConfirmRequest {
        base: None,
        files: Vec::new(),
        release: true,
        ..claim
    };
    let mut buf = Vec::new();
    assert!(release.write(&mut Output::new(&mut buf, 1 << 20)).is_err());
    let forged = forged("u", 0, 64 | 4, 0, |_| Ok(()));
    assert!(reads(&forged).is_err(), "a claimed release");
    assert!(reads(&forged_claim()).unwrap().claim);
}

/// A claim with no base, no name and no files, forged.
fn forged_claim() -> Vec<u8> {
    forged("u", 0, 64, 0, |_| Ok(()))
}

/// The most sources a request names, each at its longest.
fn most_sources() -> Vec<String> {
    (0..MAX_CONFIRM_SOURCES)
        .map(|i| format!("{i}{}", "s".repeat(MAX_CONFIRM_SOURCE_BYTES - 1)))
        .collect()
}

// docs/specs/ebs-accept AC-6
#[test]
fn sources_round_trip_and_a_split_commit_naming_the_most_still_fits() {
    for (count, key_len) in [(1000, 30), (300, MAX_CONFIRM_KEY_BYTES)] {
        for batch in split_files((0..count).map(|i| file(i, key_len)).collect()) {
            let request = CopyConfirmRequest {
                sources: most_sources(),
                ..request(batch)
            };
            let bytes = bytes_of(|out| request.write(out));
            assert!(bytes.len() <= 64 << 10, "{} bytes", bytes.len());
            assert_eq!(reads(&bytes).unwrap(), request);
        }
    }
    // None named: no flag and no byte, as an older holder reads it.
    let bare = CopyConfirmRequest {
        index_uuid: "u".to_owned(),
        ..CopyConfirmRequest::default()
    };
    assert_eq!(
        bytes_of(|out| bare.write(out)),
        forged("u", 0, 0, 0, |_| Ok(())),
        "byte for byte the encoding before sources"
    );
    let plain = request(Vec::new());
    let named = CopyConfirmRequest {
        sources: vec!["n1".to_owned()],
        ..plain.clone()
    };
    assert!(bytes_of(|out| named.write(out)).len() > bytes_of(|out| plain.write(out)).len());
    assert_eq!(
        Refusal::of(Refusal::NoPeerCopy.code()),
        Some(Refusal::NoPeerCopy)
    );
}

// docs/specs/ebs-accept AC-6
#[test]
fn bad_sources_are_refused_written_or_read() {
    let base = request(Vec::new());
    let too_many = CopyConfirmRequest {
        sources: (0..=MAX_CONFIRM_SOURCES).map(|i| i.to_string()).collect(),
        ..base.clone()
    };
    let too_long = CopyConfirmRequest {
        sources: vec!["x".repeat(MAX_CONFIRM_SOURCE_BYTES + 1)],
        ..base.clone()
    };
    let empty = CopyConfirmRequest {
        sources: vec![String::new()],
        ..base.clone()
    };
    let release = CopyConfirmRequest {
        base: None,
        release: true,
        sources: vec!["n1".to_owned()],
        ..base.clone()
    };
    for bad in [too_many, too_long, empty, release] {
        let mut bytes = Vec::new();
        assert!(
            bad.write(&mut Output::new(&mut bytes, 1 << 20)).is_err(),
            "{:?}",
            bad.sources
        );
    }
    // Read: the flag with no count, past the count, an empty id, a release.
    let with = |flags: i64, ids: &'static [&'static str], count: i32| {
        bytes_of(move |out| {
            TaskId::default().write(out)?;
            out.string("u")?;
            out.vlong(0)?;
            out.vlong(0)?;
            out.vlong(0)?;
            out.vlong(flags)?;
            out.vint(count)?;
            for id in ids {
                out.string(id)?;
            }
            out.vint(0)
        })
    };
    assert!(reads(&with(FLAG_SOURCES, &[], 0)).is_err(), "none named");
    assert!(reads(&with(FLAG_SOURCES, &[""], 1)).is_err(), "an empty id");
    assert!(
        reads(&with(FLAG_SOURCES, &["a"; 9], 9)).is_err(),
        "past the most"
    );
    assert!(
        reads(&with(FLAG_SOURCES | FLAG_RELEASE, &["a"], 1)).is_err(),
        "a release"
    );
    let good = reads(&with(FLAG_SOURCES, &["a", "b"], 2)).unwrap();
    assert_eq!(good.sources, ["a", "b"]);
}
