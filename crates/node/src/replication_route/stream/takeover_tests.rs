use oss_format::NodeLease;

use super::super::Inner;
use super::{look_again, note, takeable_at};
use crate::writer::migrate::follow::{Follow, State};

fn lease(node: &str, ephemeral: &str, lifetime: Option<i64>) -> NodeLease {
    let mut l = NodeLease::new(node, ephemeral, "127.0.0.1:1", 0);
    l.lifetime_millis = lifetime;
    l
}

fn record(node: Option<&str>, ephemeral: Option<&str>, started: u64) -> Follow {
    Follow {
        follower: "copy".into(),
        follower_uuid: "Fu".into(),
        leader_alias: "east".into(),
        leader_index: "logs".into(),
        leader_uuid: "Lu".into(),
        leader_bucket: None,
        shards: 1,
        state: State::Bootstrapping,
        reason: None,
        started_millis: started,
        node: node.map(Into::into),
        ephemeral: ephemeral.map(Into::into),
    }
}

#[test]
fn a_first_copy_may_be_taken_two_of_the_longest_lease_lifetimes_after_its_start() {
    assert_eq!(takeable_at(&[lease("a", "1", None)], 5), 120_005);
    let live = [lease("a", "1", Some(10_000)), lease("b", "2", Some(30_000))];
    assert_eq!(takeable_at(&live, 5), 60_005);
}

#[test]
fn a_first_copy_is_taken_only_once_its_starter_is_gone_and_it_is_old() {
    let live = [lease("a", "1", Some(10_000))];
    // The members not known yet, or its starter live: once they change.
    assert_eq!(
        look_again(&[], &record(Some("b"), Some("2"), 0), 99_999),
        Some(u64::MAX)
    );
    assert_eq!(
        look_again(&live, &record(Some("a"), Some("1"), 0), 99_999),
        Some(u64::MAX)
    );
    // Its starter's node restarted as another process: gone.
    assert_eq!(
        look_again(&live, &record(Some("a"), Some("0"), 0), 99_999),
        None
    );
    // Young: at two lifetimes after its start.
    assert_eq!(
        look_again(&live, &record(Some("b"), Some("2"), 0), 19_999),
        Some(20_000)
    );
    assert_eq!(
        look_again(&live, &record(Some("b"), Some("2"), 0), 20_000),
        None
    );
    // An older build's record names no starter: its age alone counts.
    assert_eq!(look_again(&live, &record(None, None, 0), 20_000), None);
}

#[test]
fn waiting_first_copies_are_bounded_but_one_noted_moves_its_time() {
    let mut inner = Inner::default();
    for n in 0..super::MAX_NUDGED {
        note(&mut inner, &format!("f{n}"), 1, 7);
    }
    note(&mut inner, "over", 1, 7);
    assert!(!inner.first_copies.contains_key("over"));
    note(&mut inner, "f0", 2, 9);
    assert_eq!(inner.first_copies.get("f0"), Some(&(2, 9)));
    assert_eq!(inner.first_copies.len(), super::MAX_NUDGED);
}
