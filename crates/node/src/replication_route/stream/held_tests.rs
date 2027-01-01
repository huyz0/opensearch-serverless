use std::sync::Arc;

use super::{Budget, Came, Table};
use crate::writer::migrate::follow::{Follow, State};

fn follow(name: &str, shards: u32) -> Arc<Follow> {
    Arc::new(Follow {
        follower: name.to_owned(),
        follower_uuid: format!("{name}-uuid"),
        leader_alias: "remote".to_owned(),
        leader_index: "leader".to_owned(),
        leader_uuid: "leader-uuid".to_owned(),
        leader_bucket: None,
        shards,
        state: State::Syncing,
        reason: None,
        reason_kind: None,
        epoch: 0,
        started_millis: 7,
        node: None,
        ephemeral: None,
        claimed_millis: None,
    })
}

const WAITS: (u64, u64) = (10, 80);

#[test]
fn shards_come_due_earliest_first_and_each_keeps_its_own_backoff() {
    let mut t = Table::default();
    t.hold(follow("a", 2), 1, 3, 0);
    assert_eq!(t.shards(), 2);
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 0)));
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 1)));
    assert_eq!(t.pop_due(1_000), None);
    // Shard 0 lands; shard 1 lands nothing three times: 10, 20, 40.
    t.after(("a", 0), Came::Landed, 0, WAITS);
    t.after(("a", 1), Came::Idle, 0, WAITS);
    assert_eq!(t.next_due(), Some(10));
    assert_eq!(t.pop_due(10), Some(("a".to_owned(), 0)));
    assert_eq!(t.pop_due(10), Some(("a".to_owned(), 1)));
    t.after(("a", 1), Came::Idle, 10, WAITS);
    assert_eq!(t.pop_due(29), None);
    assert_eq!(t.pop_due(30), Some(("a".to_owned(), 1)));
    t.after(("a", 1), Came::Idle, 30, WAITS);
    assert_eq!(t.next_due(), Some(70));
    // The wait stops at idle_max, and a landing brings it back to poll.
    for at in [70, 150, 230] {
        assert_eq!(t.pop_due(at), Some(("a".to_owned(), 1)));
        t.after(("a", 1), Came::Idle, at, WAITS);
    }
    assert_eq!(t.next_due(), Some(310));
    assert_eq!(t.pop_due(310), Some(("a".to_owned(), 1)));
    t.after(("a", 1), Came::Landed, 310, WAITS);
    assert_eq!(t.next_due(), Some(320));
}

#[test]
fn a_dropped_or_copying_shard_is_not_polled() {
    let mut t = Table::default();
    t.hold(follow("a", 1), 1, 3, 0);
    t.hold(follow("b", 1), 1, 4, 5);
    t.copying("a", 0);
    assert_eq!(t.pop_due(5), Some(("b".to_owned(), 0)));
    assert_eq!(t.pop_due(5), None);
    t.after(("a", 0), Came::Landed, 5, WAITS);
    assert!(t.drop_follow("a").is_some());
    assert_eq!(t.next_due(), None);
    assert_eq!(t.shards(), 1);
    assert!(t.of_bucket(3).is_empty());
    assert_eq!(t.of_bucket(4), vec!["b".to_owned()]);
}

#[test]
fn holding_the_same_follow_again_keeps_its_schedule() {
    let mut t = Table::default();
    t.hold(follow("a", 1), 1, 3, 0);
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 0)));
    t.after(("a", 0), Came::Landed, 0, WAITS);
    t.hold(follow("a", 1), 2, 3, 0);
    assert_eq!(t.get_mut("a").map(|h| h.generation), Some(2));
    assert_eq!(t.next_due(), Some(10));
    // Another start into the name is another follow: due at once.
    let mut other = (*follow("a", 1)).clone();
    other.started_millis = 8;
    t.hold(Arc::new(other), 3, 3, 1);
    assert_eq!(t.next_due(), Some(1));
    assert_eq!(t.shards(), 1);
}

#[test]
fn polls_draw_on_a_budget_of_requests_a_second() {
    let mut b = Budget::default();
    // Empty at first: a second at 2 a second fills it.
    assert!(!b.may_poll(0, 2));
    assert!(b.may_poll(1_000, 2));
    b.spend(1, 2);
    assert!(b.may_poll(1_000, 2));
    b.spend(2, 2);
    assert!(!b.may_poll(1_000, 2));
    // One request in debt at 2 a second: ready 500 ms on.
    assert_eq!(b.ready_at(2), 1_501);
    assert!(b.may_poll(1_501, 2));
    // Debt is bounded by one second's worth.
    b.spend(100, 2);
    assert!(b.may_poll(2_502, 2));
}

#[test]
fn a_follow_is_counted_at_its_names_and_shards() {
    let small = Table::bytes_of(&follow("a", 1));
    let large = Table::bytes_of(&follow("a", 100));
    assert_eq!(large.saturating_sub(small), 99 * 96);
}

fn member(name: &str, bucket: &str) -> Arc<Follow> {
    let mut f = (*follow(name, 1)).clone();
    f.leader_bucket = Some(bucket.to_owned());
    f.leader_uuid = format!("{name}-leader");
    Arc::new(f)
}

#[test]
fn followers_of_one_leader_bucket_are_found_together_and_not_while_copying() {
    let mut t = Table::default();
    t.hold(member("a", "s01-0"), 1, 3, 0);
    t.hold(member("b", "s01-0"), 1, 4, 0);
    t.hold(member("c", "s01-0"), 1, 5, 0);
    t.hold(member("other", "s02-0"), 1, 3, 0);
    t.hold(follow("plain", 1), 1, 3, 0);
    let names = |t: &mut Table, of: &str| -> Vec<String> {
        t.bucket_mates(of, 0)
            .into_iter()
            .map(|(f, _)| f.follower.clone())
            .collect()
    };
    assert_eq!(names(&mut t, "a"), ["b", "c"]);
    assert!(names(&mut t, "other").is_empty());
    assert!(names(&mut t, "plain").is_empty());
    // A follow whose shard copies is stepped by its copy, not a mate's read.
    t.copying("c", 0);
    assert_eq!(names(&mut t, "a"), ["b"]);
    // A dropped follow leaves its bucket; the last one empties it.
    t.drop_follow("b");
    assert!(names(&mut t, "a").is_empty());
    t.drop_follow("a");
    t.drop_follow("c");
    assert!(names(&mut t, "c").is_empty());
}

#[test]
fn a_mate_backing_off_a_failure_keeps_its_own_time() {
    let mut t = Table::default();
    t.hold(member("a", "s01-0"), 1, 3, 0);
    t.hold(member("b", "s01-0"), 1, 4, 0);
    if let Some(s) = t.get_mut("b").and_then(|h| h.shards.first_mut()) {
        s.reason = Some(super::super::step::kind::STORE);
        s.due = 100;
    }
    let mates = |t: &mut Table, now| t.bucket_mates("a", now).len();
    assert_eq!(mates(&mut t, 99), 0);
    assert_eq!(mates(&mut t, 100), 1);
}

#[test]
fn mates_are_handed_the_copy_of_the_follow_that_read_their_bucket() {
    use oss_blob::{BlobStore, Emulator};
    use oss_meta::FollowCopy;
    let mut t = Table::default();
    t.hold(member("a", "s01-0"), 1, 3, 0);
    t.hold(member("b", "s01-0"), 1, 4, 0);
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let copy = Arc::new(FollowCopy::new(Arc::clone(&store), "l/", store, "f/"));
    let snapshot = Arc::new(oss_types::settings::Snapshot::default());
    if let Some(held) = t.get_mut("a") {
        held.copy = Some((snapshot, Arc::clone(&copy)));
    }
    assert_eq!(t.bucket_mates("a", 0).len(), 1);
    let given = t.get_mut("b").and_then(|h| h.copy.clone()).expect("a copy");
    assert!(Arc::ptr_eq(&given.1, &copy));
}

#[test]
fn a_shard_stepped_early_again_and_again_keeps_one_live_queue_entry() {
    let mut t = Table::default();
    t.hold(member("a", "s01-0"), 1, 3, 0);
    t.hold(member("b", "s01-0"), 1, 4, 0);
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 0)));
    assert_eq!(t.pop_due(0), Some(("b".to_owned(), 0)));
    t.after(("a", 0), Came::Idle, 0, WAITS);
    t.after(("b", 0), Came::Idle, 0, WAITS);
    // `a` lands every 10 ms and steps `b` from its read each time: `b`'s
    // due moves later, its entry stays one.
    let mut now = 0;
    for _ in 0..50 {
        now += 10;
        assert_eq!(t.pop_due(now), Some(("a".to_owned(), 0)));
        t.after(("a", 0), Came::Landed, now, WAITS);
        t.after(("b", 0), Came::Idle, now, WAITS);
        assert!(t.queue_len() <= 3, "queue {}", t.queue_len());
    }
    // `b` comes due once a's steps stop, at its own wait.
    assert_eq!(t.pop_due(now + 79), Some(("a".to_owned(), 0)));
    assert_eq!(t.pop_due(now + 79), None);
    assert_eq!(t.pop_due(now + 80), Some(("b".to_owned(), 0)));
}

#[test]
fn a_follow_held_again_under_another_leader_bucket_moves_with_it() {
    let mut t = Table::default();
    t.hold(member("a", "s01-0"), 1, 3, 0);
    t.hold(member("b", "s01-0"), 1, 4, 0);
    t.hold(member("c", "s02-0"), 1, 5, 0);
    let saw = oss_meta::Seen {
        leader: Some([1; 16]),
        follower: Some((2, 1)),
        generation: Some(40),
    };
    t.shard_mut("b", 0).unwrap().seen = saw;
    // The same follow read again naming its bucket keeps what it saw.
    t.hold(member("b", "s01-0"), 2, 4, 0);
    assert_eq!(t.shard_mut("b", 0).unwrap().seen, saw);
    // Naming another bucket, what it saw of the old one is forgotten.
    t.hold(member("b", "s02-0"), 3, 4, 0);
    assert_eq!(t.shard_mut("b", 0).unwrap().seen, oss_meta::Seen::default());
    let names = |t: &mut Table, of: &str| -> Vec<String> {
        t.bucket_mates(of, 0)
            .into_iter()
            .map(|(f, _)| f.follower.clone())
            .collect()
    };
    assert!(names(&mut t, "a").is_empty());
    assert_eq!(names(&mut t, "c"), ["b"]);
}

#[test]
fn a_busy_poller_puts_a_shard_back_a_pause_later_until_the_tries_run_out() {
    use super::{BUSY_PAUSE_MILLIS, BUSY_TRIES};
    let mut t = Table::default();
    t.hold(follow("a", 2), 1, 3, 0);
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 0)));
    assert_eq!(t.pop_due(0), Some(("a".to_owned(), 1)));
    // Each busy answer puts the shard back a pause later, keeping its wait.
    let mut at = 0;
    for _ in 0..BUSY_TRIES {
        assert!(t.busy_again(("a", 0), at));
        assert_eq!(t.pop_due(at + BUSY_PAUSE_MILLIS - 1), None);
        at += BUSY_PAUSE_MILLIS;
        assert_eq!(t.pop_due(at), Some(("a".to_owned(), 0)));
    }
    // The tries run out: the caller reads the bucket itself, and the
    // count starts again.
    assert!(!t.busy_again(("a", 0), at));
    assert!(t.busy_again(("a", 0), at));
    // A step starts it again too.
    t.after(("a", 0), Came::Idle, at, WAITS);
    for _ in 0..BUSY_TRIES {
        assert!(t.busy_again(("a", 0), at));
    }
    assert!(!t.busy_again(("a", 0), at));
    // Shard 1 was never put back; a follow not held is never put back.
    assert_eq!(t.pop_due(u64::MAX).map(|(_, s)| s), Some(0));
    assert!(!t.busy_again(("gone", 0), at));
}
