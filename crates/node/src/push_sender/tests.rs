//! The push sender: targets, answers, the open readers and resends.

use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;

struct Fixed(Vec<&'static str>);

impl PushTargets for Fixed {
    fn readers(&self, _index: &str, _shard: u32) -> Vec<String> {
        self.0.iter().map(|s| (*s).to_owned()).collect()
    }
}

/// Records every request; answers per target: open, not open, or lost.
struct Recording {
    answers: Mutex<BTreeMap<&'static str, Option<bool>>>,
    seen: Mutex<Vec<(String, PushRequest)>>,
}

impl Recording {
    fn new(answers: &[(&'static str, Option<bool>)]) -> Self {
        Self {
            answers: Mutex::new(answers.iter().copied().collect()),
            seen: Mutex::new(Vec::new()),
        }
    }

    /// From now on `target` answers `answer`.
    fn set(&self, target: &'static str, answer: Option<bool>) {
        self.answers.lock().expect("lock").insert(target, answer);
    }

    /// The targets seen since the last call, sorted, with the commit each got.
    fn drain(&self) -> Vec<(String, Vec<u8>)> {
        let mut seen: Vec<(String, Vec<u8>)> =
            std::mem::take(&mut *self.seen.lock().expect("lock"))
                .into_iter()
                .map(|(t, r)| (t, r.commit))
                .collect();
        seen.sort();
        seen
    }
}

/// Targets placement may rank differently from one push to the next.
struct Ranked(Mutex<Vec<&'static str>>);

impl PushTargets for Ranked {
    fn readers(&self, _index: &str, _shard: u32) -> Vec<String> {
        self.0
            .lock()
            .expect("lock")
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }
}

impl PushLink for Recording {
    fn send(&self, target: &str, request: &PushRequest) -> Result<bool, LinkError> {
        self.seen
            .lock()
            .expect("lock")
            .push((target.to_owned(), request.clone()));
        self.answers.lock().expect("lock")[target].ok_or(LinkError)
    }
}

fn published(shard: u32) -> Published<'static> {
    Published {
        index: "logs",
        uuid: "u1",
        shard,
        commit: b"commit-bytes",
        mapping_version: 4,
        settings_version: 2,
        other_builds_only: false,
    }
}

fn seen_targets(link: &Recording) -> Vec<String> {
    let mut targets: Vec<String> = link
        .seen
        .lock()
        .expect("lock")
        .iter()
        .map(|(t, _)| t.clone())
        .collect();
    targets.sort();
    targets
}

#[test]
fn a_published_commit_goes_once_to_each_target_as_published() {
    let sender = PushSender::new(
        Fixed(vec!["r1", "r2"]),
        Recording::new(&[("r1", Some(true)), ("r2", Some(false))]),
        true,
    );
    sender.published(published(3));
    assert_eq!(seen_targets(&sender.link), ["r1", "r2"]);
    for (_, request) in sender.link.seen.lock().expect("lock").iter() {
        assert_eq!(request.parent, TaskId::EMPTY);
        assert_eq!(request.index_name, "logs");
        assert_eq!(request.index_uuid, "u1");
        assert_eq!(request.shard, 3);
        assert_eq!(request.commit, b"commit-bytes");
        assert!(request.blocks.is_empty());
        assert_eq!(request.mapping_version, 4);
        assert_eq!(request.settings_version, 2);
    }
    assert_eq!((sender.sent(), sender.failed()), (2, 0));
}

#[test]
fn a_target_that_fails_does_not_stop_the_others() {
    let sender = PushSender::new(
        Fixed(vec!["r1", "r2", "r3"]),
        Recording::new(&[("r1", None), ("r2", Some(true)), ("r3", Some(true))]),
        true,
    );
    sender.published(published(0));
    assert_eq!(seen_targets(&sender.link), ["r1", "r2", "r3"]);
    assert_eq!((sender.sent(), sender.failed()), (2, 1));
    assert_eq!(sender.open_readers("logs", 0), ["r2", "r3"]);
}

#[test]
fn with_no_targets_or_pushing_off_nothing_is_sent() {
    let none = PushSender::new(Fixed(vec![]), Recording::new(&[]), true);
    none.published(published(0));
    assert!(none.link.seen.lock().expect("lock").is_empty());
    let off = PushSender::new(
        Fixed(vec!["r1"]),
        Recording::new(&[("r1", Some(true))]),
        false,
    );
    off.published(published(0));
    assert!(off.link.seen.lock().expect("lock").is_empty());
    assert_eq!((off.sent(), off.failed()), (0, 0));
}

#[test]
fn readers_that_answered_open_are_remembered_until_one_says_not() {
    let sender = PushSender::new(
        Fixed(vec!["r1", "r2"]),
        Recording::new(&[("r1", Some(true)), ("r2", Some(true))]),
        true,
    );
    sender.published(published(0));
    assert_eq!(sender.open_readers("logs", 0), ["r1", "r2"]);
    assert!(sender.open_readers("logs", 1).is_empty());
    assert!(sender.open_readers("other", 0).is_empty());
    let closed = PushSender {
        targets: Fixed(vec!["r1", "r2"]),
        link: Recording::new(&[("r1", Some(false)), ("r2", Some(true))]),
        enabled: true,
        open: Mutex::new(std::mem::take(&mut *sender.open.lock().expect("lock"))),
        owing: Mutex::new(Owing::default()),
        sent: AtomicU64::new(0),
        failed: AtomicU64::new(0),
        resent: AtomicU64::new(0),
    };
    closed.published(published(0));
    assert_eq!(closed.open_readers("logs", 0), ["r2"]);
}

#[test]
fn a_shard_with_no_open_reader_is_not_remembered() {
    let sender = PushSender::new(
        Fixed(vec!["r1"]),
        Recording::new(&[("r1", Some(false))]),
        true,
    );
    sender.published(published(0));
    assert_eq!(sender.remembered_shards(), 0);
}

#[test]
fn the_remembered_shards_stay_within_the_bound() {
    let sender = PushSender::new(
        Fixed(vec!["r1"]),
        Recording::new(&[("r1", Some(true))]),
        true,
    );
    let bound = u32::try_from(MAX_SHARDS).expect("small");
    for shard in 0..bound {
        sender.published(published(shard));
        assert_eq!(sender.remembered_shards(), shard as usize + 1);
    }
    // A shard already remembered is replaced, not counted again.
    sender.published(published(0));
    assert_eq!(sender.remembered_shards(), MAX_SHARDS);
    // A new one past the bound forgets the one pushed to longest ago, and
    // only it: shard 0 was pushed to again, so shard 1 goes.
    sender.published(published(bound));
    assert_eq!(sender.remembered_shards(), MAX_SHARDS);
    assert_eq!(sender.evicted(), 1);
    assert_eq!(sender.open_readers("logs", bound), ["r1"]);
    assert_eq!(sender.open_readers("logs", 0), ["r1"]);
    assert!(sender.open_readers("logs", 1).is_empty());
    assert_eq!(sender.open_readers("logs", 2), ["r1"]);
}

mod retry;

#[test]
fn readers_told_on_many_threads_at_once_are_all_kept() {
    let sender = PushSender::new(Fixed(vec![]), Recording::new(&[]), true);
    std::thread::scope(|scope| {
        for t in 0..8 {
            let sender = &sender;
            scope.spawn(move || {
                for n in 0..200 {
                    sender.holds("logs", 0, &format!("r{t}-{n}"));
                }
            });
        }
    });
    assert_eq!(sender.open_readers("logs", 0).len(), 1600);
}
