use oss_format::NodeLease;

use super::super::Inner;
use super::{Waiting, look_again, note, starters_left, takeable_at};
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
        reason_kind: None,
        epoch: 0,
        started_millis: started,
        node: node.map(Into::into),
        ephemeral: ephemeral.map(Into::into),
        claimed_millis: None,
    }
}

fn waiting(at: u64, starter: Option<(&str, &str)>) -> Waiting {
    Waiting {
        bucket: 1,
        at,
        starter: starter.map(|(n, e)| (n.into(), e.into())),
    }
}

#[test]
fn a_first_copy_may_be_taken_two_of_the_longest_lease_lifetimes_after_its_start_or_claim() {
    let r = record(Some("b"), Some("2"), 5);
    assert_eq!(takeable_at(&[lease("a", "1", None)], &r), 120_005);
    let live = [lease("a", "1", Some(10_000)), lease("b", "2", Some(30_000))];
    assert_eq!(takeable_at(&live, &r), 60_005);
    // Taken over later: counted from the takeover.
    let claimed = Follow {
        claimed_millis: Some(1_000),
        ..r.clone()
    };
    assert_eq!(takeable_at(&live, &claimed), 61_000);
    // An older build's record names no starter: an hour.
    assert_eq!(takeable_at(&live, &record(None, None, 5)), 3_600_005);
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
    assert_eq!(
        look_again(&live, &record(None, None, 0), 20_000),
        Some(3_600_000)
    );
}

#[test]
fn waiting_first_copies_are_bounded_but_one_noted_moves_its_time() {
    let mut inner = Inner::default();
    for n in 0..super::MAX_NUDGED {
        note(&mut inner, &format!("f{n}"), waiting(7, None));
    }
    note(&mut inner, "over", waiting(7, None));
    assert!(!inner.first_copies.contains_key("over"));
    note(&mut inner, "f0", waiting(9, None));
    assert_eq!(inner.first_copies.get("f0").map(|w| w.at), Some(9));
    assert_eq!(inner.first_copies.len(), super::MAX_NUDGED);
}

#[test]
fn a_member_change_looks_again_only_at_first_copies_whose_starter_left() {
    let mut inner = Inner::default();
    note(&mut inner, "kept", waiting(u64::MAX, Some(("a", "1"))));
    note(&mut inner, "left", waiting(u64::MAX, Some(("b", "2"))));
    note(&mut inner, "young", waiting(50, Some(("b", "2"))));
    // The members not known: nothing moves.
    starters_left(&mut inner, &[], 10);
    assert_eq!(inner.first_copies["left"].at, u64::MAX);
    starters_left(&mut inner, &[lease("a", "1", None)], 10);
    assert_eq!(inner.first_copies["kept"].at, u64::MAX);
    assert_eq!(inner.first_copies["left"].at, 10);
    assert_eq!(inner.first_copies["young"].at, 50);
}
