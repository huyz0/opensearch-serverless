use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};

use super::super::super::lock;
use super::{Seal, Seals, begin, close, key, read, resume};

const BASE: &str = "base/";

#[test]
fn a_seal_reads_back_as_written_and_refuses_what_is_not_one() {
    let seal = Seal {
        epoch: 7,
        sealed: 6,
    };
    assert_eq!(Seal::parse(seal.to_json().as_bytes()), Ok(seal));
    assert!(Seal::parse(br#"{"epoch":1}"#).is_err());
    assert!(Seal::parse(br#"{"epoch":-1,"sealed":0}"#).is_err());
    assert!(Seal::parse(b"not json").is_err());
}

#[test]
fn each_start_seals_every_earlier_run() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(read(&store, BASE, "t"), Ok(None));
    assert_eq!(begin(&store, BASE, "t"), Ok(1));
    let first = read(&store, BASE, "t").expect("reads").map(|(s, _)| s);
    assert_eq!(
        first,
        Some(Seal {
            epoch: 1,
            sealed: 0
        })
    );
    assert_eq!(begin(&store, BASE, "t"), Ok(2));
    let second = read(&store, BASE, "t").expect("reads").map(|(s, _)| s);
    assert_eq!(
        second,
        Some(Seal {
            epoch: 2,
            sealed: 1
        }),
        "the second start seals the first run"
    );
    assert_eq!(begin(&store, BASE, "other"), Ok(1), "a seal is per target");
    assert_eq!(store.meter().count(S3Op::List), 0, "a seal is never listed");
}

#[test]
fn a_cutover_seals_its_own_run_once_and_a_replaced_run_cannot() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(begin(&store, BASE, "t"), Ok(1));
    assert_eq!(begin(&store, BASE, "t"), Ok(2));
    assert_eq!(
        close(&store, (BASE, "t"), 1, None),
        Ok(false),
        "run 1 was replaced"
    );
    assert_eq!(close(&store, (BASE, "t"), 2, None), Ok(true));
    assert_eq!(
        close(&store, (BASE, "t"), 2, None),
        Ok(true),
        "a try whose answer was lost seals again"
    );
    assert_eq!(
        read(&store, BASE, "t").expect("reads").map(|(s, _)| s),
        Some(Seal {
            epoch: 2,
            sealed: 2
        })
    );
    assert_eq!(begin(&store, BASE, "t"), Ok(3));
    assert_eq!(
        close(&store, (BASE, "t"), 2, None),
        Ok(false),
        "run 3 replaced it"
    );
}

#[test]
fn a_seal_that_is_not_one_fails_the_start() {
    let store = Emulator::new(1 << 20, 3);
    let created = store.create_register(&key(BASE, "t"), b"garbage");
    assert!(created.is_ok());
    assert!(begin(&store, BASE, "t").is_err());
    assert!(close(&store, (BASE, "t"), 1, None).is_err());
}

#[test]
fn a_holder_reads_a_seal_until_it_sees_it_sealed_then_reads_no_more() {
    let store = Arc::new(Emulator::new(1 << 20, 3));
    let seals = Seals::default();
    assert_eq!(
        seals.sealed("t", 1),
        Ok(false),
        "no store set: nothing is checked"
    );
    assert!(
        seals
            .store
            .set((Arc::clone(&store) as Arc<dyn BlobStore>, BASE.to_owned()))
            .is_ok()
    );
    assert_eq!(seals.sealed("t", 1), Ok(false), "no run started yet");
    assert_eq!(begin(&*store, BASE, "t"), Ok(1));
    assert_eq!(seals.sealed("t", 1), Ok(false));
    let gets = store.meter().count(S3Op::Get);
    assert_eq!(seals.sealed("t", 1), Ok(false));
    assert_eq!(
        store.meter().count(S3Op::Get),
        gets.saturating_add(1),
        "an open run is read again for each bulk"
    );
    assert_eq!(begin(&*store, BASE, "t"), Ok(2));
    assert_eq!(seals.sealed("t", 1), Ok(true), "run 2 sealed run 1");
    let gets = store.meter().count(S3Op::Get);
    assert_eq!(seals.sealed("t", 1), Ok(true));
    assert_eq!(store.meter().count(S3Op::Get), gets, "a seal seen is kept");
    assert_eq!(seals.sealed("t", 2), Ok(false), "run 2 is open");
    assert!(close(&*store, (BASE, "t"), 2, None).expect("closes"));
    assert_eq!(seals.sealed("t", 2), Ok(true), "its cutover sealed run 2");
}

#[test]
fn a_cutover_seal_whose_answer_was_lost_is_found_sealed_on_its_next_try() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(begin(&store, BASE, "t"), Ok(1));
    store.lose_response_next(S3Op::Put, 1);
    let puts = store.meter().count(S3Op::Put);
    assert_eq!(close(&store, (BASE, "t"), 1, None), Ok(true));
    assert_eq!(
        store.meter().count(S3Op::Put),
        puts + 2,
        "the lost swap landed, and its retry wrote the seal unchanged"
    );
    assert_eq!(
        read(&store, BASE, "t").expect("reads").map(|(s, _)| s),
        Some(Seal {
            epoch: 1,
            sealed: 1
        })
    );
}

#[test]
fn a_seal_stops_trying_at_its_deadline_or_after_its_tries() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(begin(&store, BASE, "t"), Ok(1));
    store.fail_next(S3Op::Get, 1);
    let past = std::time::Instant::now();
    let gets = store.meter().count(S3Op::Get);
    assert!(close(&store, (BASE, "t"), 1, Some(past)).is_err());
    assert_eq!(
        store.meter().count(S3Op::Get),
        gets + 1,
        "one try, none after the deadline"
    );
    store.fail_next(S3Op::Get, 8);
    assert!(
        close(&store, (BASE, "t"), 1, None).is_err(),
        "every try failed"
    );
    assert!(
        begin(&store, BASE, "t").is_err(),
        "a start's tries fail alike"
    );
    assert_eq!(
        close(&store, (BASE, "t"), 1, None),
        Ok(true),
        "the store is back"
    );
}

#[test]
fn a_holder_forgets_every_seal_it_saw_once_it_saw_too_many() {
    let store = Arc::new(Emulator::new(1 << 24, 3));
    let seals = Seals::default();
    assert!(
        seals
            .store
            .set((Arc::clone(&store) as Arc<dyn BlobStore>, BASE.to_owned()))
            .is_ok()
    );
    assert_eq!(begin(&*store, BASE, "t"), Ok(1));
    assert_eq!(begin(&*store, BASE, "t"), Ok(2));
    assert_eq!(seals.sealed("t", 1), Ok(true));
    for n in 0..super::MAX_REMEMBERED {
        assert_eq!(seals.sealed(&format!("u{n}"), 1), Ok(false));
    }
    assert!(lock(&seals.seen).len() <= super::MAX_REMEMBERED);
    let gets = store.meter().count(S3Op::Get);
    assert_eq!(seals.sealed("t", 1), Ok(true));
    assert_eq!(
        store.meter().count(S3Op::Get),
        gets + 1,
        "forgotten, so read again"
    );
}

#[test]
fn a_resume_moves_the_seal_on_only_for_the_latest_run_short_of_its_cutover() {
    let store = Emulator::new(1 << 20, 3);
    assert_eq!(begin(&store, BASE, "t"), Ok(1));
    assert_eq!(
        resume(&store, BASE, "t", 1),
        Ok(Ok(2)),
        "run 1 stopped short"
    );
    let moved = read(&store, BASE, "t").expect("reads").map(|(s, _)| s);
    assert_eq!(
        moved,
        Some(Seal {
            epoch: 2,
            sealed: 1
        }),
        "and is sealed by its resume"
    );
    let replaced = resume(&store, BASE, "t", 1).expect("reads");
    assert!(
        replaced.as_ref().is_err_and(|e| e.contains("later run")),
        "{replaced:?}"
    );
    assert_eq!(close(&store, (BASE, "t"), 2, None), Ok(true));
    let cut = resume(&store, BASE, "t", 2).expect("reads");
    assert!(
        cut.as_ref().is_err_and(|e| e.contains("cutover")),
        "a run that sealed itself reached its cutover: {cut:?}"
    );
    assert_eq!(
        read(&store, BASE, "t").expect("reads").map(|(s, _)| s),
        Some(Seal {
            epoch: 2,
            sealed: 2
        }),
        "a refused resume writes nothing"
    );
}
