//! docs/specs/ebs-drain AC-13: a drain started on its own thread once, and
//! its status as the drain routes answer it.

use super::*;

// docs/specs/ebs-drain AC-13
#[test]
fn ac13_a_drain_starts_once_on_its_thread_and_says_drained_at_the_end() {
    let link = Link::confirming();
    let held = FakeHeld::with(&[]);
    let record: Arc<FakeRecord> = Arc::default();
    let run = drain(
        &held,
        FakeQuiet::quiet(),
        &FakeCommits::with(&[]),
        &record,
        &link,
        (2, 2),
        true,
    );
    let idle = run.drain.status().to_json(true);
    assert_eq!(
        idle,
        r#"{"drained":false,"evacuates":true,"phase":"idle","held":0,"released":0,"waiting":{},"started_at":0,"last_progress_at":0}"#
    );
    assert!(
        run.drain.start().expect("starts"),
        "the first call starts it"
    );
    assert!(!run.drain.start().expect("no thread"), "a second does not");
    let end = Instant::now() + Duration::from_secs(10);
    while run.drain.status().phase != Phase::Drained {
        assert!(Instant::now() < end, "{:?}", run.drain.status());
        std::thread::yield_now();
    }
    assert_eq!(
        record.calls.load(Ordering::SeqCst),
        1,
        "one run, one reconcile"
    );
    assert!(
        run.drain
            .status()
            .to_json(false)
            .starts_with(r#"{"drained":false,"#),
        "drained, not settled"
    );
    assert_eq!(
        run.drain.status().to_json(true),
        format!(
            r#"{{"drained":true,"evacuates":true,"phase":"drained","held":0,"released":0,"waiting":{{}},"started_at":{NOW},"last_progress_at":0}}"#
        )
    );
}

// docs/specs/ebs-drain AC-13
#[test]
fn ac13_the_status_names_every_phase_and_each_waiting_reason() {
    let mut status = crate::ebs_drain::DrainStatus {
        phase: Phase::Evacuating,
        held: 3,
        released: 1,
        waiting: BTreeMap::new(),
        started_at: 5,
        last_progress_at: 7,
    };
    status.waiting.insert(Waiting::Fleet, 1);
    status.waiting.insert(Waiting::Confirming, 2);
    assert_eq!(
        status.to_json(true),
        r#"{"drained":false,"evacuates":true,"phase":"evacuating","held":3,"released":1,"waiting":{"fleet":1,"confirming":2},"started_at":5,"last_progress_at":7}"#
    );
    let names: Vec<&str> = [
        Phase::Idle,
        Phase::Barrier,
        Phase::Evacuating,
        Phase::Reconciling,
        Phase::Drained,
        Phase::Stopped,
    ]
    .into_iter()
    .map(Phase::as_str)
    .collect();
    assert_eq!(
        names,
        [
            "idle",
            "barrier",
            "evacuating",
            "reconciling",
            "drained",
            "stopped"
        ]
    );
}
