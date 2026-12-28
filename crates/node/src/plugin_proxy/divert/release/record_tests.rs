//! Tests of the release record. A test file under `#[cfg(test)]`.

use oss_blob::{BlobStore, Emulator, S3Op};

use super::json::MAX_REASON_BYTES;
use super::{Lost, MAX_RECORD_BYTES, Record, Step, begin, claim, key, read, read_held, take_over};

const BASE: &str = "base/";

fn record() -> Record {
    Record {
        name: "logs".into(),
        uuid: "u1".into(),
        id: "r1".into(),
        stock_base: "stock/".into(),
        versions: None,
        step: Step::Planned,
        landed: 0,
        runner: "n1-a".into(),
        takeovers: 0,
        started_millis: 10,
        expires_millis: 1_000,
        reason: None,
        stuck: None,
    }
}

fn store() -> Emulator {
    Emulator::new(1 << 20, 3)
}

#[test]
fn a_record_reads_back_as_written_and_refuses_what_is_not_one() {
    let r = record();
    assert_eq!(Record::parse(r.to_json().as_bytes()), Ok(r.clone()));
    let full = Record {
        versions: Some([3, -1, 7]),
        step: Step::Deleting,
        landed: 4,
        takeovers: 2,
        reason: Some("a \"quoted\" reason".into()),
        stuck: None,
        ..r.clone()
    };
    assert_eq!(Record::parse(full.to_json().as_bytes()), Ok(full.clone()));
    for step in Step::ALL {
        let moved = Record { step, ..r.clone() };
        assert_eq!(Record::parse(moved.to_json().as_bytes()), Ok(moved));
    }
    let text = full.to_json();
    for (from, to) in [
        ("\"deleting\"", "\"lost\""),
        ("\"format\":\"1\"", "\"format\":\"2\""),
        ("\"expires_millis\":1000", "\"expires_millis\":\"1000\""),
        ("\"started_millis\":10", "\"started_millis\":-10"),
        ("\"landed\":4", "\"landed\":4294967296"),
        ("\"takeovers\":2", "\"takeovers\":4294967296"),
        ("\"runner\":\"n1-a\"", "\"runner\":1"),
        ("\"uuid\":\"u1\",", ""),
        ("\"stock_base\":\"stock/\",", ""),
        ("[3,-1,7]", "[3,-1]"),
        ("[3,-1,7]", "[3,\"x\",7]"),
        ("[3,-1,7]", "3"),
    ] {
        assert!(text.contains(from), "{from}");
        let bad = text.replace(from, to);
        assert!(Record::parse(bad.as_bytes()).is_err(), "{bad}");
    }
    assert!(Record::parse(b"not json").is_err());
    let largest = text.replace("\"landed\":4", "\"landed\":4294967295");
    assert_eq!(
        Record::parse(largest.as_bytes()).map(|r| r.landed),
        Ok(u32::MAX)
    );
}

#[test]
fn a_reason_is_cut_to_its_escaped_size_on_a_character_boundary() {
    let fits = |reason: String| {
        let r = Record {
            reason: Some(reason),
            stuck: None,
            ..record()
        };
        Record::parse(r.to_json().as_bytes())
            .expect("parses")
            .reason
            .expect("kept")
    };
    let wide = fits(format!("x{}", "é".repeat(MAX_REASON_BYTES)));
    assert_eq!(wide.len(), MAX_REASON_BYTES - 1, "x and whole é's only");
    assert!(wide.starts_with('x'));
    let controls = fits("\u{1}".repeat(MAX_REASON_BYTES));
    assert_eq!(controls.len(), MAX_REASON_BYTES / 6);
    let quotes = fits("\"".repeat(MAX_REASON_BYTES));
    assert_eq!(quotes.len(), MAX_REASON_BYTES / 2);
    let short = fits("short".into());
    assert_eq!(short, "short");
    let exact = fits("a".repeat(MAX_REASON_BYTES));
    assert_eq!(exact.len(), MAX_REASON_BYTES);
    // Giving up never fails for the size of its reason.
    let store = store();
    let mut held = begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    held.give_up(&store, BASE, &"\u{1}".repeat(1 << 16), 2_000)
        .expect("gives up");
}

#[test]
fn only_one_release_of_a_name_is_recorded() {
    let store = store();
    assert_eq!(read(&store, BASE, "logs"), Ok(None));
    assert!(begin(&store, BASE, record()).expect("creates").is_some());
    assert!(
        begin(&store, BASE, record()).expect("reads").is_none(),
        "a second release of the name is refused"
    );
    assert_eq!(read(&store, BASE, "logs"), Ok(Some(record())));
}

#[test]
fn steps_move_forward_and_giving_up_is_its_own_way() {
    let store = store();
    let mut held = begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    held.renew(&store, BASE, (Step::Marked, 0), 2_000)
        .expect("forward");
    held.renew(&store, BASE, (Step::Marked, 0), 3_000)
        .expect("the same step renews the claim");
    held.plan(&store, BASE, [1, 2, 3], 3_000).expect("plans");
    held.renew(&store, BASE, (Step::Blocked, 2), 3_000)
        .expect("forward");
    for back in [Step::Marked, Step::GivingUp] {
        assert!(matches!(
            held.renew(&store, BASE, (back, 0), 4_000),
            Err(Lost::Failed(_))
        ));
    }
    let back = read(&store, BASE, "logs").expect("reads").expect("kept");
    assert_eq!(
        (back.step, back.landed, back.versions, back.expires_millis),
        (Step::Blocked, 2, Some([1, 2, 3]), 3_000),
        "a refused move writes nothing"
    );
    held.give_up(&store, BASE, "why", 5_000).expect("gives up");
    held.renew(&store, BASE, (Step::GivingUp, 2), 6_000)
        .expect("a give-up renews its claim");
    assert!(matches!(
        held.renew(&store, BASE, (Step::Deleting, 2), 7_000),
        Err(Lost::Failed(_)),
    ));

    let other = Record {
        name: "metrics".into(),
        ..record()
    };
    let mut deleting = begin(&store, BASE, other).expect("creates").expect("new");
    deleting
        .renew(&store, BASE, (Step::Deleting, 1), 2_000)
        .expect("forward");
    assert!(matches!(
        deleting.give_up(&store, BASE, "why", 3_000),
        Err(Lost::Failed(_))
    ));
    let back = read(&store, BASE, "metrics").expect("reads").expect("kept");
    assert_eq!(back.step, Step::Deleting);
}

#[test]
fn the_runner_renews_and_a_stale_runner_loses() {
    let store = store();
    let mut held = begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    held.renew(&store, BASE, (Step::Marked, 0), 2_000)
        .expect("renews");
    assert_eq!(
        (held.left(1_500), held.left(2_000), held.left(9_000)),
        (500, 0, 0)
    );

    // Before the claim runs out, nobody takes it over.
    assert!(
        take_over(&store, BASE, "logs", "n2-b", 1_999, 5_000)
            .expect("reads")
            .is_none()
    );
    // At its end another node takes it over, and the old runner loses.
    let mut taken = take_over(&store, BASE, "logs", "n2-b", 2_000, 5_000)
        .expect("reads")
        .expect("ran out");
    let r = &taken.record;
    assert_eq!(
        (r.runner.as_str(), r.step, r.takeovers, r.expires_millis),
        ("n2-b", Step::Marked, 1, 5_000)
    );
    assert_eq!(
        held.renew(&store, BASE, (Step::Blocked, 0), 9_000),
        Err(Lost::Moved)
    );
    assert_eq!(
        held.record.step,
        Step::Marked,
        "a lost write changes nothing"
    );
    taken
        .give_up(&store, BASE, "the block was refused", 6_000)
        .expect("gives up");
    let back = read(&store, BASE, "logs").expect("reads").expect("kept");
    assert_eq!(back.step, Step::GivingUp);
    assert_eq!(back.reason.as_deref(), Some("the block was refused"));
    assert_eq!(held.finish(&store, BASE), Err(Lost::Moved));
    taken.finish(&store, BASE).expect("deletes");
    assert_eq!(read(&store, BASE, "logs"), Ok(None));
    assert!(
        take_over(&store, BASE, "logs", "n3-c", 10_000, 20_000)
            .expect("reads")
            .is_none(),
        "nothing to take over"
    );
}

#[test]
fn of_two_takeovers_from_one_read_only_one_wins() {
    let store = store();
    begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    let first = read_held(&store, BASE, "logs")
        .expect("reads")
        .expect("kept");
    let second = read_held(&store, BASE, "logs")
        .expect("reads")
        .expect("kept");
    let won = claim(&store, BASE, first, "n2-b", 1_000, 5_000)
        .expect("writes")
        .expect("ran out");
    assert!(matches!(
        claim(&store, BASE, second, "n3-c", 1_000, 6_000),
        Ok(None)
    ));
    let back = read(&store, BASE, "logs").expect("reads").expect("kept");
    assert_eq!(back, won.record);
    assert_eq!((back.runner.as_str(), back.takeovers), ("n2-b", 1));
}

#[test]
fn a_write_whose_answer_was_lost_is_kept_when_it_landed() {
    let store = store();
    store.lose_response_next(S3Op::Put, 1);
    let mut held = begin(&store, BASE, record())
        .expect("read back")
        .expect("its own record");
    store.lose_response_next(S3Op::Put, 1);
    held.renew(&store, BASE, (Step::Marked, 0), 2_000)
        .expect("read back");
    held.renew(&store, BASE, (Step::Blocked, 0), 3_000)
        .expect("still held after a lost answer");
    store.lose_response_next(S3Op::Put, 1);
    let mut taken = take_over(&store, BASE, "logs", "n2-b", 3_000, 5_000)
        .expect("read back")
        .expect("its own claim");
    assert_eq!(
        held.renew(&store, BASE, (Step::Copied, 0), 9_000),
        Err(Lost::Moved)
    );
    taken
        .renew(&store, BASE, (Step::Copied, 1), 6_000)
        .expect("the taker holds it");
    store.lose_response_next(S3Op::Delete, 1);
    taken.finish(&store, BASE).expect("gone, so done");
    assert_eq!(read(&store, BASE, "logs"), Ok(None));
}

#[test]
fn a_write_that_failed_and_did_not_land_is_a_failure() {
    let store = store();
    store.fail_next(S3Op::Put, 1);
    assert!(begin(&store, BASE, record()).is_err());
    assert_eq!(read(&store, BASE, "logs"), Ok(None));
    let mut held = begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    store.fail_next(S3Op::Put, 1);
    assert!(matches!(
        held.renew(&store, BASE, (Step::Marked, 0), 2_000),
        Err(Lost::Failed(_))
    ));
    held.renew(&store, BASE, (Step::Marked, 0), 2_000)
        .expect("a retry from the same generation lands");
    store.fail_next(S3Op::Put, 1);
    assert!(take_over(&store, BASE, "logs", "n2-b", 2_000, 5_000).is_err());
    store.fail_next(S3Op::Delete, 1);
    assert!(matches!(held.finish(&store, BASE), Err(Lost::Failed(_))));
    assert!(read(&store, BASE, "logs").expect("reads").is_some());
    store.fail_next(S3Op::Get, 1);
    assert!(read(&store, BASE, "logs").is_err());
}

#[test]
fn each_call_costs_its_requests_and_none_lists() {
    let store = store();
    let cost = |f: &mut dyn FnMut()| {
        let before = store.meter().total();
        f();
        store.meter().total() - before
    };
    let mut held = None;
    assert_eq!(
        cost(&mut || held = begin(&store, BASE, record()).expect("creates")),
        1
    );
    let mut held = held.expect("new");
    assert_eq!(
        cost(&mut || held
            .renew(&store, BASE, (Step::Marked, 0), 1_000)
            .expect("renews")),
        1
    );
    assert_eq!(
        cost(&mut || held.plan(&store, BASE, [1, 1, 1], 1_000).expect("plans")),
        1
    );
    assert_eq!(cost(&mut || drop(read(&store, BASE, "logs"))), 1);
    let mut taken = None;
    assert_eq!(
        cost(&mut || taken = take_over(&store, BASE, "logs", "n2-b", 1_000, 5_000).expect("reads")),
        2
    );
    let mut taken = taken.expect("ran out");
    assert_eq!(
        cost(&mut || assert_eq!(
            held.renew(&store, BASE, (Step::Blocked, 0), 9_000),
            Err(Lost::Moved)
        )),
        1,
        "a stale runner's write"
    );
    assert_eq!(
        cost(&mut || taken.give_up(&store, BASE, "why", 6_000).expect("gives up")),
        1
    );
    let before = store.meter().total();
    taken.finish(&store, BASE).expect("deletes");
    assert_eq!(store.meter().total() - before, 1);
    assert_eq!(store.meter().count(S3Op::List), 0);
}

#[test]
fn a_record_too_large_is_refused_before_any_write() {
    let store = store();
    let huge = Record {
        runner: "n".repeat(MAX_RECORD_BYTES),
        ..record()
    };
    assert!(begin(&store, BASE, huge).is_err());
    assert_eq!(read(&store, BASE, "logs"), Ok(None));
    assert_eq!(store.meter().total(), 1, "only the read");
}

#[test]
fn a_record_of_exactly_the_bound_is_kept() {
    let store = store();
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
    assert!(begin(&store, BASE, exact.clone()).expect("fits").is_some());
    assert_eq!(read(&store, BASE, "logs"), Ok(Some(exact)));
    let over = Record {
        name: "other".into(),
        runner: "n".repeat(room + 1),
        ..record()
    };
    assert!(begin(&store, BASE, over).is_err());
}

#[test]
fn each_name_has_its_own_register_under_the_base() {
    assert_eq!(key(BASE, "logs"), "base/releases/logs");
    let store = store();
    begin(&store, BASE, record())
        .expect("creates")
        .expect("new");
    let other = Record {
        name: "metrics".into(),
        ..record()
    };
    assert!(
        begin(&store, BASE, other.clone())
            .expect("creates")
            .is_some()
    );
    assert_eq!(read(&store, BASE, "metrics"), Ok(Some(other)));
    assert_eq!(read(&store, "other/", "logs"), Ok(None));
}
