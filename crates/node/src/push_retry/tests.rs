//! The pushes owed to silent readers: replaced by newer ones, probed with a
//! growing wait, bounded, and given up.

use oss_transport::stream::TaskId;

use super::*;

fn request(commit: &[u8]) -> Arc<PushRequest> {
    Arc::new(PushRequest {
        parent: TaskId::EMPTY,
        index_name: "logs".to_owned(),
        index_uuid: "u1".to_owned(),
        shard: 0,
        commit: commit.to_vec(),
        blocks: Vec::new(),
        mapping_version: -1,
        settings_version: -1,
    })
}

fn key(shard: u32, target: &str) -> OwedKey {
    ("logs".to_owned(), shard, target.to_owned())
}

#[test]
fn a_silent_reader_is_probed_after_each_longer_wait_and_given_up_after_its_attempts() {
    let start = Instant::now();
    let mut owing = Owing::default();
    owing.owe(key(0, "r1"), &request(b"a"), start);
    owing.owe(key(1, "r1"), &request(b"b"), start);
    assert!(owing.is_silent("r1") && !owing.is_silent("r2"));
    let mut at = start;
    let mut waits = Vec::new();
    let given_up = loop {
        let due = owing.next_due().expect("silent");
        waits.push(due.duration_since(at));
        assert!(owing.probes(due - Duration::from_millis(1), 8).is_empty());
        let mut probes = owing.probes(due, 8);
        assert_eq!(probes.len(), 1, "one probe a reader");
        at = due;
        if let Some(shards) = owing.unanswered(probes.pop().expect("probe"), at, false) {
            break shards;
        }
        assert_eq!(owing.len(), 2, "the probe is owed again");
    };
    assert_eq!(
        waits,
        [100, 400, 1600, 6400].map(Duration::from_millis).to_vec()
    );
    assert_eq!(given_up, [("logs".to_owned(), 0), ("logs".to_owned(), 1)]);
    assert_eq!((owing.len(), owing.dropped()), (0, 2));
    assert_eq!(owing.next_due(), None);
    assert!(!owing.is_silent("r1"));
}

#[test]
fn a_newer_push_keeps_the_readers_wait_and_replaces_the_owed_one() {
    let start = Instant::now();
    let mut owing = Owing::default();
    owing.owe(key(0, "r1"), &request(b"old"), start);
    let probe = owing.probes(start + FIRST_WAIT, 8).pop().expect("probe");
    assert!(owing.unanswered(probe, start + FIRST_WAIT, false).is_none());
    let later = start + FIRST_WAIT * 2;
    owing.owe(key(0, "r1"), &request(b"new"), later);
    assert_eq!(
        owing.next_due(),
        Some(start + FIRST_WAIT + wait(1)),
        "a publish does not restart the reader's wait"
    );
    let probe = owing
        .probes(start + FIRST_WAIT + wait(1), 8)
        .pop()
        .expect("probe");
    assert_eq!(probe.1.commit, b"new");
}

#[test]
fn a_reader_that_answers_its_probe_is_owed_the_rest_at_once() {
    let now = Instant::now();
    let mut owing = Owing::default();
    for shard in 0..3 {
        owing.owe(key(shard, "r1"), &request(b"c"), now);
    }
    owing.owe(key(0, "r2"), &request(b"c"), now);
    let probes = owing.probes(now + FIRST_WAIT, 8);
    assert_eq!(probes.len(), 2, "one for each reader");
    let rest = owing.answered("r1");
    assert_eq!(
        rest.iter().map(|(k, _)| k.1).collect::<Vec<_>>(),
        [1, 2],
        "the probe was the first"
    );
    assert!(!owing.is_silent("r1"));
    assert_eq!(owing.len(), 0, "r2's probe is out");
}

#[test]
fn a_reader_whose_pushes_were_all_answered_since_is_no_longer_probed() {
    let now = Instant::now();
    let mut owing = Owing::default();
    owing.owe(key(0, "r1"), &request(b"c"), now);
    owing.settle(&key(0, "r1"));
    assert!(owing.probes(now + FIRST_WAIT, 8).is_empty());
    assert_eq!(owing.next_due(), None);
}

#[test]
fn probes_go_to_at_most_the_readers_asked_for_and_the_rest_stay_due() {
    let now = Instant::now();
    let mut owing = Owing::default();
    for n in 0..10 {
        owing.owe(key(0, &format!("r{n}")), &request(b"c"), now);
    }
    assert_eq!(owing.probes(now + FIRST_WAIT, 4).len(), 4);
    assert_eq!(owing.next_due(), Some(now + FIRST_WAIT));
    assert_eq!(owing.probes(now + FIRST_WAIT, 100).len(), 6);
}

#[test]
fn past_the_bound_a_failed_push_is_dropped_and_an_owed_one_still_replaced() {
    let now = Instant::now();
    let mut owing = Owing::default();
    for n in 0..MAX_OWED {
        owing.owe(key(0, &format!("r{n}")), &request(b"a"), now);
    }
    owing.owe(key(0, "one-more"), &request(b"a"), now);
    assert_eq!((owing.len(), owing.dropped()), (MAX_OWED, 1));
    assert!(!owing.is_silent("one-more"));
    owing.owe(key(0, "r0"), &request(b"b"), now);
    assert_eq!((owing.len(), owing.dropped()), (MAX_OWED, 1));
}

#[test]
fn a_silent_reader_that_keeps_its_lease_is_probed_on_at_the_longest_wait() {
    let start = Instant::now();
    let mut owing = Owing::default();
    owing.owe(key(0, "r1"), &request(b"a"), start);
    let mut at = start;
    let mut waits = Vec::new();
    for _ in 0..8 {
        let due = owing.next_due().expect("still probed");
        waits.push(due.duration_since(at));
        at = due;
        let probe = owing.probes(at, 8).pop().expect("probe");
        assert!(owing.unanswered(probe, at, true).is_none());
    }
    assert_eq!(
        waits,
        [100, 400, 1600, 6400, 25_600, 60_000, 60_000, 60_000]
            .map(Duration::from_millis)
            .to_vec()
    );
    assert_eq!(owing.len(), 1, "the push is still owed");
    let probe = owing
        .probes(owing.next_due().expect("due"), 8)
        .pop()
        .expect("probe");
    assert!(
        owing.unanswered(probe, at, false).is_some(),
        "given up once its lease is gone"
    );
}
