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
