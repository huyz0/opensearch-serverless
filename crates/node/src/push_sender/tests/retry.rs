//! The push sender's resends: silent readers, probes, catch-up and the
//! bounds on what runs at once.

use super::*;

fn with_commit(shard: u32, commit: &'static [u8]) -> Published<'static> {
    Published {
        commit,
        ..published(shard)
    }
}

fn pair(commit: &[u8]) -> Vec<(String, Vec<u8>)> {
    vec![("r1".to_owned(), commit.to_vec())]
}

#[test]
fn an_unanswered_push_is_sent_again_when_due_until_the_reader_answers() {
    let sender = PushSender::new(Fixed(vec!["r1"]), Recording::new(&[("r1", None)]), true);
    let start = Instant::now();
    sender.published_at(with_commit(0, b"c1"), Some(start));
    assert_eq!(sender.link.drain(), pair(b"c1"));
    let due = sender.next_retry().expect("owed");
    assert_eq!(due, start + crate::push_retry::FIRST_WAIT);
    sender.retry_due(due - std::time::Duration::from_millis(1));
    assert!(sender.link.drain().is_empty(), "not before it is due");
    sender.retry_due(due);
    assert_eq!(sender.link.drain(), pair(b"c1"));
    sender.link.set("r1", Some(true));
    let due = sender.next_retry().expect("still owed");
    sender.retry_due(due);
    assert_eq!(sender.link.drain(), pair(b"c1"));
    assert_eq!((sender.owed(), sender.next_retry()), (0, None));
    assert_eq!(sender.open_readers("logs", 0), ["r1"]);
    // The publish's one send failed; the two after it were probes.
    assert_eq!((sender.sent(), sender.failed(), sender.resent()), (0, 1, 2));
}

#[test]
fn a_newer_publish_replaces_the_push_owed_to_a_reader() {
    let sender = PushSender::new(Fixed(vec!["r1"]), Recording::new(&[("r1", None)]), true);
    let start = Instant::now();
    sender.published_at(with_commit(0, b"old"), Some(start));
    sender.published_at(with_commit(0, b"new"), Some(start));
    sender.link.drain();
    assert_eq!(sender.owed(), 1);
    sender.link.set("r1", Some(true));
    sender.retry_due(start + crate::push_retry::FIRST_WAIT);
    assert_eq!(sender.link.drain(), pair(b"new"));
    sender.published_at(with_commit(0, b"newer"), Some(start));
    sender.link.drain();
    assert_eq!(sender.owed(), 0, "an answered push settles what was owed");
}

#[test]
fn a_reader_that_never_answers_is_given_up_and_no_longer_counted_open() {
    let sender = PushSender::new(
        Ranked(Mutex::new(vec!["r1"])),
        Recording::new(&[("r1", Some(true))]),
        true,
    );
    sender.published_at(with_commit(0, b"c1"), Some(Instant::now()));
    assert_eq!(sender.open_readers("logs", 0), ["r1"]);
    // The reader stops answering, and placement no longer ranks it.
    sender.link.set("r1", None);
    *sender.targets.0.lock().expect("lock") = vec![];
    sender.published_at(with_commit(0, b"c2"), Some(Instant::now()));
    assert_eq!(sender.link.drain(), [pair(b"c1"), pair(b"c2")].concat());
    let mut resends = 0;
    while let Some(due) = sender.next_retry() {
        sender.retry_due(due);
        resends += 1;
    }
    assert_eq!(resends, crate::push_retry::ATTEMPTS);
    assert_eq!(sender.abandoned(), 1);
    assert!(sender.open_readers("logs", 0).is_empty());
    sender.published_at(with_commit(0, b"c3"), Some(Instant::now()));
    sender.link.drain();
    assert_eq!(sender.owed(), 0, "nothing is pushed to it any more");
}

#[test]
fn a_reader_with_the_shard_open_hears_of_commits_after_placement_ranks_it_lower() {
    let sender = PushSender::new(
        Ranked(Mutex::new(vec!["r1"])),
        Recording::new(&[("r1", Some(true)), ("r2", Some(false))]),
        true,
    );
    sender.published(with_commit(0, b"c1"));
    *sender.targets.0.lock().expect("lock") = vec!["r2"];
    sender.published(with_commit(0, b"c2"));
    assert_eq!(
        sender.link.drain(),
        [("r1", b"c1"), ("r1", b"c2"), ("r2", b"c2")]
            .map(|(t, c)| (t.to_owned(), c.to_vec()))
            .to_vec()
    );
    // Once it answers that it no longer has the shard open, it hears no more.
    sender.link.set("r1", Some(false));
    sender.published(with_commit(0, b"c3"));
    sender.published(with_commit(0, b"c4"));
    assert_eq!(
        sender.link.drain(),
        [("r1", b"c3"), ("r2", b"c3"), ("r2", b"c4")]
            .map(|(t, c)| (t.to_owned(), c.to_vec()))
            .to_vec()
    );
}

#[test]
fn a_push_only_other_builds_hear_of_skips_the_open_readers_of_this_build() {
    let sender = PushSender::new(
        Fixed(vec!["r1"]),
        Recording::new(&[("r1", Some(true))]),
        true,
    );
    sender.published(published(0));
    sender.link.drain();
    sender.published(Published {
        other_builds_only: true,
        ..published(0)
    });
    assert!(sender.link.drain().is_empty());
}

#[test]
fn a_dead_reader_of_a_busy_shard_costs_one_probe_a_wait_and_is_given_up() {
    let sender = PushSender::new(
        Ranked(Mutex::new(vec!["r1"])),
        Recording::new(&[("r1", Some(true))]),
        true,
    );
    let start = Instant::now();
    sender.published_at(with_commit(0, b"c0"), Some(start));
    sender.link.drain();
    sender.link.set("r1", None);
    *sender.targets.0.lock().expect("lock") = vec![];
    // A publish every 10 ms for longer than every probe's wait together.
    let mut sends = 0;
    let mut at = start;
    for n in 0..1000_u32 {
        at = start + std::time::Duration::from_millis(10 * u64::from(n + 1));
        sender.published_at(with_commit(0, b"c"), Some(at));
        if sender.next_retry().is_some_and(|due| due <= at) {
            sender.retry_due(at);
        }
        sends += sender.link.drain().len();
    }
    // The first publish after it died, then one probe a wait.
    assert_eq!(sends, 1 + crate::push_retry::ATTEMPTS as usize, "by {at:?}");
    assert_eq!(sender.failed(), 1);
    assert!(sender.open_readers("logs", 0).is_empty(), "given up");
    assert_eq!(sender.owed(), 0);
}

#[test]
fn a_reader_back_after_its_probe_gets_the_newest_commit_of_each_shard_it_was_owed() {
    let sender = PushSender::new(Fixed(vec!["r1"]), Recording::new(&[("r1", None)]), true);
    let start = Instant::now();
    for shard in 0..3 {
        sender.published_at(with_commit(shard, b"old"), Some(start));
        sender.published_at(with_commit(shard, b"new"), Some(start));
    }
    assert_eq!(sender.link.drain().len(), 1, "one send, then it is silent");
    sender.link.set("r1", Some(true));
    sender.retry_due(start + crate::push_retry::FIRST_WAIT);
    let seen: Vec<(String, i32, Vec<u8>)> =
        std::mem::take(&mut *sender.link.seen.lock().expect("lock"))
            .into_iter()
            .map(|(t, r)| (t, r.shard, r.commit))
            .collect();
    let mut shards: Vec<i32> = seen.iter().map(|s| s.1).collect();
    shards.sort_unstable();
    assert_eq!(shards, [0, 1, 2]);
    assert!(seen.iter().all(|s| s.2 == b"new"));
    assert_eq!((sender.owed(), sender.next_retry()), (0, None));
    assert_eq!(sender.open_readers("logs", 2), ["r1"]);
}

/// Counts the sends in flight at once.
struct Concurrent {
    now: std::sync::atomic::AtomicUsize,
    most: std::sync::atomic::AtomicUsize,
}

impl PushLink for Concurrent {
    fn send(&self, _: &str, _: &PushRequest) -> Result<bool, LinkError> {
        let now = self.now.fetch_add(1, Ordering::SeqCst).saturating_add(1);
        self.most.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(2));
        self.now.fetch_sub(1, Ordering::SeqCst);
        Ok(true)
    }
}

#[test]
fn many_sends_go_at_most_max_parallel_at_once() {
    let names: Vec<&'static str> = (0..MAX_PARALLEL * 3)
        .map(|n| &*Box::leak(format!("r{n}").into_boxed_str()))
        .collect();
    let sender = PushSender::new(
        Fixed(names),
        Concurrent {
            now: std::sync::atomic::AtomicUsize::new(0),
            most: std::sync::atomic::AtomicUsize::new(0),
        },
        true,
    );
    sender.published(published(0));
    assert_eq!(
        sender.sent(),
        u64::try_from(MAX_PARALLEL * 3).expect("small")
    );
    let most = sender.link.most.load(Ordering::SeqCst);
    assert!(most <= MAX_PARALLEL, "{most}");
}

/// Ranks no reader; `r1` holds its lease while `leased` says so.
struct Leased(std::sync::atomic::AtomicBool);

impl PushTargets for Leased {
    fn readers(&self, _index: &str, _shard: u32) -> Vec<String> {
        Vec::new()
    }

    fn is_member(&self, reader: &str) -> bool {
        reader == "r1" && self.0.load(Ordering::SeqCst)
    }
}

#[test]
fn a_reader_silent_past_its_attempts_but_still_leased_hears_the_commit_when_back() {
    let sender = PushSender::new(
        Leased(std::sync::atomic::AtomicBool::new(true)),
        Recording::new(&[("r1", Some(true))]),
        true,
    );
    // r1 has the shard open, then goes quiet for a minute and more.
    sender.holds("logs", 0, "r1");
    sender.link.set("r1", None);
    let start = Instant::now();
    sender.published_at(with_commit(0, b"missed"), Some(start));
    for _ in 0..(crate::push_retry::ATTEMPTS + 2) {
        let due = sender.next_retry().expect("still probed");
        sender.retry_due(due);
    }
    assert_eq!(sender.abandoned(), 0);
    assert_eq!(sender.open_readers("logs", 0), ["r1"]);
    sender.link.drain();
    sender.link.set("r1", Some(true));
    sender.retry_due(sender.next_retry().expect("still probed"));
    assert_eq!(sender.link.drain(), pair(b"missed"));
    assert_eq!((sender.owed(), sender.next_retry()), (0, None));
    // Once its lease is gone, a silent reader is given up.
    sender.link.set("r1", None);
    sender.targets.0.store(false, Ordering::SeqCst);
    sender.published_at(with_commit(0, b"later"), Some(start));
    while let Some(due) = sender.next_retry() {
        sender.retry_due(due);
    }
    assert_eq!(sender.abandoned(), 1);
    assert!(sender.open_readers("logs", 0).is_empty());
}

/// Answers the first `answers` sends, then none.
struct AnswersThen {
    answers: std::sync::atomic::AtomicUsize,
    seen: std::sync::atomic::AtomicUsize,
}

impl PushLink for AnswersThen {
    fn send(&self, _: &str, _: &PushRequest) -> Result<bool, LinkError> {
        self.seen.fetch_add(1, Ordering::SeqCst);
        // One atomic step: a wave sends in parallel, and a load then a store
        // let two sends take the last answer.
        self.answers
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .map(|_| true)
            .map_err(|_| LinkError)
    }
}

#[test]
fn a_reader_that_fails_while_catching_up_is_owed_the_rest_without_sending_it() {
    let sender = PushSender::new(
        Leased(std::sync::atomic::AtomicBool::new(true)),
        AnswersThen {
            answers: std::sync::atomic::AtomicUsize::new(0),
            seen: std::sync::atomic::AtomicUsize::new(0),
        },
        true,
    );
    let start = Instant::now();
    let shards = u32::try_from(MAX_PARALLEL * 4).expect("small");
    for shard in 0..shards {
        sender.holds("logs", shard, "r1");
        sender.published_at(with_commit(shard, b"c"), Some(start));
    }
    assert_eq!(
        sender.link.seen.load(Ordering::SeqCst),
        1,
        "silent after one"
    );
    // It answers the probe and the first wave after it, then dies.
    sender
        .link
        .answers
        .store(1 + MAX_PARALLEL, Ordering::SeqCst);
    sender.link.seen.store(0, Ordering::SeqCst);
    sender.retry_due(sender.next_retry().expect("due"));
    assert_eq!(
        sender.link.seen.load(Ordering::SeqCst),
        1 + 2 * MAX_PARALLEL,
        "the probe, the wave it answered, and the wave it failed"
    );
    assert_eq!(sender.owed(), MAX_PARALLEL * 4 - 1 - MAX_PARALLEL);
    assert!(sender.next_retry().is_some(), "it is probed again");
}

#[test]
fn a_round_catches_up_at_most_its_bound_and_the_next_probe_sends_the_rest() {
    let sender = PushSender::new(
        Leased(std::sync::atomic::AtomicBool::new(true)),
        AnswersThen {
            answers: std::sync::atomic::AtomicUsize::new(0),
            seen: std::sync::atomic::AtomicUsize::new(0),
        },
        true,
    );
    let start = Instant::now();
    let shards = u32::try_from(MAX_CATCH_UP * 2 + 1).expect("small");
    for shard in 0..shards {
        sender.holds("logs", shard, "r1");
        sender.published_at(with_commit(shard, b"c"), Some(start));
    }
    sender.link.answers.store(usize::MAX, Ordering::SeqCst);
    sender.link.seen.store(0, Ordering::SeqCst);
    sender.retry_due(sender.next_retry().expect("due"));
    assert_eq!(sender.link.seen.load(Ordering::SeqCst), 1 + MAX_CATCH_UP);
    assert_eq!(sender.owed(), MAX_CATCH_UP);
    sender.retry_due(sender.next_retry().expect("due again"));
    assert_eq!(
        sender.link.seen.load(Ordering::SeqCst),
        2 * (1 + MAX_CATCH_UP) - 1
    );
    assert_eq!((sender.owed(), sender.next_retry()), (0, None));
}

#[test]
fn a_silent_reader_placement_still_ranks_is_sent_nothing_but_probes() {
    let sender = PushSender::new(
        Fixed(vec!["r1", "r2"]),
        Recording::new(&[("r1", None), ("r2", Some(true))]),
        true,
    );
    let start = Instant::now();
    for _ in 0..20 {
        sender.published_at(with_commit(0, b"c"), Some(start));
    }
    let seen = sender.link.drain();
    let to_r1 = seen.iter().filter(|(t, _)| t == "r1").count();
    assert_eq!((to_r1, seen.len()), (1, 21), "r2 hears every commit");
    assert_eq!(sender.owed(), 1);
}
