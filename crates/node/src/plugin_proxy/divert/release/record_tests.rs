//! Tests of the release record. A test file under `#[cfg(test)]`.

use oss_blob::{BlobStore, Emulator, S3Op};

use super::{Lost, MAX_REASON_BYTES, MAX_RECORD_BYTES, Record, Step, begin, key, read, take_over};

fn record() -> Record {
    Record {
        name: "logs".into(),
        uuid: "u1".into(),
        id: "r1".into(),
        step: Step::Planned,
        runner: "n1".into(),
        expires_millis: 1_000,
        reason: None,
    }
}

#[test]
fn a_record_reads_back_as_written_and_refuses_what_is_not_one() {
    let r = record();
    assert_eq!(Record::parse(r.to_json().as_bytes()), Ok(r.clone()));
    for step in [
        Step::Marked,
        Step::Blocked,
        Step::Copied,
        Step::Created,
        Step::GivingUp,
    ] {
        let moved = Record {
            step,
            reason: Some("a \"quoted\" reason".into()),
            ..r.clone()
        };
        assert_eq!(Record::parse(moved.to_json().as_bytes()), Ok(moved));
    }
    let text = r.to_json();
    for (from, to) in [
        ("\"planned\"", "\"lost\""),
        ("\"expires_millis\":1000", "\"expires_millis\":\"1000\""),
        ("\"runner\":\"n1\"", "\"runner\":1"),
        ("\"uuid\":\"u1\",", ""),
    ] {
        assert!(text.contains(from), "{from}");
        assert!(
            Record::parse(text.replace(from, to).as_bytes()).is_err(),
            "{to}"
        );
    }
    assert!(Record::parse(b"not json").is_err());
}

#[test]
fn a_long_reason_is_cut_on_a_character_boundary() {
    let long = format!("x{}", "é".repeat(MAX_REASON_BYTES));
    let r = Record {
        reason: Some(long),
        ..record()
    };
    let back = Record::parse(r.to_json().as_bytes()).expect("parses");
    let reason = back.reason.expect("kept");
    assert_eq!(reason.len(), MAX_REASON_BYTES - 1, "x and whole é's only");
    assert!(reason.starts_with('x'));
}

#[test]
fn only_one_release_of_a_name_is_recorded() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(read(&store, "base/", "logs"), Ok(None));
    let held = begin(&store, "base/", record()).expect("creates");
    assert!(held.is_some());
    assert_eq!(
        begin(&store, "base/", record())
            .expect("reads")
            .map(|h| h.record),
        None,
        "a second release of the name is refused"
    );
    assert_eq!(read(&store, "base/", "logs"), Ok(Some(record())));
}

#[test]
fn the_runner_renews_and_a_stale_runner_loses() {
    let store = Emulator::new(1 << 20, 3);
    let mut held = begin(&store, "base/", record())
        .expect("creates")
        .expect("new");
    held.renew(&store, "base/", Step::Marked, 2_000)
        .expect("renews");
    assert_eq!(held.record.step, Step::Marked);
    let back = read(&store, "base/", "logs").expect("reads").expect("kept");
    assert_eq!((back.step, back.expires_millis), (Step::Marked, 2_000));

    // Before the claim runs out, nobody takes it over.
    assert!(
        take_over(&store, "base/", "logs", "n2", 1_999, 5_000)
            .expect("reads")
            .is_none()
    );
    // At its end another node takes it over, and the old runner loses.
    let mut taken = take_over(&store, "base/", "logs", "n2", 2_000, 5_000)
        .expect("reads")
        .expect("ran out");
    assert_eq!(
        (taken.record.runner.as_str(), taken.record.step),
        ("n2", Step::Marked)
    );
    assert_eq!(
        held.renew(&store, "base/", Step::Blocked, 9_000),
        Err(Lost::Moved)
    );
    assert_eq!(
        held.record.step,
        Step::Marked,
        "a lost write changes nothing"
    );
    taken
        .give_up(&store, "base/", "the block was refused", 6_000)
        .expect("gives up");
    let back = read(&store, "base/", "logs").expect("reads").expect("kept");
    assert_eq!(back.step, Step::GivingUp);
    assert_eq!(back.reason.as_deref(), Some("the block was refused"));
    assert_eq!(held.finish(&store, "base/"), Err(Lost::Moved));
    taken.finish(&store, "base/").expect("deletes");
    assert_eq!(read(&store, "base/", "logs"), Ok(None));
    assert!(
        take_over(&store, "base/", "logs", "n3", 10_000, 20_000)
            .expect("reads")
            .is_none(),
        "nothing to take over"
    );
}

#[test]
fn a_takeover_raced_by_another_loses_quietly() {
    let store = Emulator::new(1 << 20, 3);
    let mut first = begin(&store, "base/", record())
        .expect("creates")
        .expect("new");
    let mut second = take_over(&store, "base/", "logs", "n2", 1_000, 5_000)
        .expect("reads")
        .expect("ran out");
    second
        .renew(&store, "base/", Step::Blocked, 6_000)
        .expect("renews");
    assert_eq!(
        first.renew(&store, "base/", Step::Marked, 7_000),
        Err(Lost::Moved)
    );
}

#[test]
fn each_write_is_one_request_and_none_lists() {
    let store = Emulator::new(1 << 20, 3);
    let mut held = begin(&store, "base/", record())
        .expect("creates")
        .expect("new");
    let puts = store.meter().count(S3Op::Put);
    held.renew(&store, "base/", Step::Marked, 2_000)
        .expect("renews");
    assert_eq!(store.meter().count(S3Op::Put), puts + 1);
    let gets = store.meter().count(S3Op::Get);
    let _ = read(&store, "base/", "logs");
    assert_eq!(store.meter().count(S3Op::Get), gets + 1);
    assert_eq!(store.meter().count(S3Op::List), 0);
}

#[test]
fn a_record_too_large_is_refused_before_any_write() {
    let store = Emulator::new(1 << 20, 3);
    let huge = Record {
        runner: "n".repeat(super::MAX_RECORD_BYTES),
        ..record()
    };
    assert!(begin(&store, "base/", huge).is_err());
    assert_eq!(read(&store, "base/", "logs"), Ok(None));
}

#[test]
fn a_record_of_exactly_the_bound_is_kept() {
    let store = Emulator::new(1 << 20, 3);
    let bare = Record {
        runner: String::new(),
        ..record()
    };
    let room = MAX_RECORD_BYTES - bare.to_json().len();
    let exact = Record {
        runner: "n".repeat(room),
        ..record()
    };
    assert_eq!(exact.to_json().len(), MAX_RECORD_BYTES);
    assert!(begin(&store, "base/", exact).expect("fits").is_some());
    let over = Record {
        name: "other".into(),
        runner: "n".repeat(room + 1),
        ..record()
    };
    assert!(begin(&store, "base/", over).is_err());
}

#[test]
fn each_name_has_its_own_register_under_the_base() {
    assert_eq!(key("base/", "logs"), "base/releases/logs");
    let store = Emulator::new(1 << 20, 3);
    begin(&store, "base/", record())
        .expect("creates")
        .expect("new");
    let other = Record {
        name: "metrics".into(),
        ..record()
    };
    assert!(
        begin(&store, "base/", other.clone())
            .expect("creates")
            .is_some()
    );
    assert_eq!(read(&store, "base/", "metrics"), Ok(Some(other)));
    assert_eq!(read(&store, "other/", "logs"), Ok(None));
}
