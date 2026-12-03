use super::*;

fn table() -> WatchTable {
    let mut t = WatchTable::default();
    t.on_watch("logs", "u1", 0, 100, 1_000);
    t
}

#[test]
fn a_commit_below_the_threshold_sends_nothing_and_at_it_sends_once_named() {
    let t = table();
    assert_eq!(t.on_commit("u1", 0, 99), None);
    let sent = t.on_commit("u1", 0, 100).unwrap();
    assert_eq!(
        (
            sent.index.as_str(),
            sent.uuid.as_str(),
            sent.shard,
            sent.docs
        ),
        ("logs", "u1", 0, 100)
    );
}

#[test]
fn an_unanswered_report_is_sent_again_at_the_next_commit() {
    let t = table();
    assert!(t.on_commit("u1", 0, 100).is_some());
    assert!(t.on_commit("u1", 0, 120).is_some());
}

#[test]
fn a_settled_answer_drops_the_watch() {
    let mut t = table();
    t.on_answer(
        "logs",
        "u1",
        0,
        ThresholdResponse {
            settled: true,
            next: 0,
        },
        1_000,
    );
    assert_eq!(t.on_commit("u1", 0, 500), None);
    assert_eq!(t.len(), 0);
}

#[test]
fn a_short_answer_raises_the_threshold_and_never_lowers_it() {
    let mut t = table();
    t.on_answer(
        "logs",
        "u1",
        0,
        ThresholdResponse {
            settled: false,
            next: 180,
        },
        1_000,
    );
    assert_eq!(t.on_commit("u1", 0, 150), None);
    assert!(t.on_commit("u1", 0, 180).is_some());
    t.on_answer(
        "logs",
        "u1",
        0,
        ThresholdResponse {
            settled: false,
            next: 50,
        },
        1_000,
    );
    assert_eq!(t.on_commit("u1", 0, 120), None);
}

#[test]
fn a_watch_for_another_uuid_or_shard_is_not_this_one() {
    let t = table();
    assert_eq!(t.on_commit("u2", 0, 1_000), None);
    assert_eq!(t.on_commit("u1", 1, 1_000), None);
}

#[test]
fn a_watch_that_is_not_refreshed_expires_and_a_refresh_extends_it() {
    let mut t = table();
    t.expire(1_000 + WATCH_TTL_MS - 1);
    assert_eq!(t.len(), 1);
    t.on_watch("logs", "u1", 0, 100, 5_000);
    t.expire(1_000 + WATCH_TTL_MS);
    assert_eq!(t.len(), 1);
    t.expire(5_000 + WATCH_TTL_MS);
    assert!(t.is_empty());
}

#[test]
fn a_refresh_resets_the_threshold_to_the_owners_and_a_closed_shard_forgets() {
    let mut t = table();
    t.on_answer(
        "logs",
        "u1",
        0,
        ThresholdResponse {
            settled: false,
            next: 180,
        },
        1_000,
    );
    t.on_watch("logs", "u1", 0, 100, 2_000);
    assert!(t.on_commit("u1", 0, 100).is_some());
    t.forget("u1", 0);
    assert_eq!(t.len(), 0);
}

#[test]
fn a_not_settled_answer_to_a_hello_starts_a_watch() {
    let mut t = WatchTable::default();
    t.on_answer(
        "logs",
        "u1",
        4,
        ThresholdResponse {
            settled: false,
            next: 70,
        },
        9_000,
    );
    assert_eq!(t.on_commit("u1", 4, 69), None);
    assert_eq!(t.on_commit("u1", 4, 70).unwrap().index, "logs");
    t.on_answer(
        "logs",
        "u2",
        4,
        ThresholdResponse {
            settled: true,
            next: 0,
        },
        9_000,
    );
    assert_eq!(t.len(), 1);
}
