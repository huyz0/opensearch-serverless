use std::sync::Arc;

use oss_meta::Seen;

use super::super::held::Came;
use super::super::step::{Outcome, kind};
use super::super::{Inner, Tuning};
use super::{Then, drop_same, next_copy, settle_held};
use crate::writer::migrate::follow::{Follow, State, Why};

fn follow(started: u64, reason: Option<&str>) -> Arc<Follow> {
    Arc::new(Follow {
        follower: "copy".to_owned(),
        follower_uuid: "copy-uuid".to_owned(),
        leader_alias: "east".to_owned(),
        leader_index: "logs".to_owned(),
        leader_uuid: "logs-uuid".to_owned(),
        leader_bucket: None,
        shards: 2,
        state: State::Syncing,
        reason: reason.map(str::to_owned),
        reason_kind: None,
        epoch: 0,
        started_millis: started,
        node: None,
        ephemeral: None,
        claimed_millis: None,
    })
}

fn tuning() -> Tuning {
    Tuning::of(None)
}

fn settle(inner: &mut Inner, f: &Arc<Follow>, shard: u32, outcome: Outcome) -> Then {
    settle_held(inner, (f, shard), outcome, Seen::default(), (0, &tuning()))
}

#[test]
fn a_reason_is_written_once_a_change_and_cleared_when_every_shard_passes() {
    let mut inner = Inner::default();
    let f = follow(7, None);
    inner.table.hold(Arc::clone(&f), 3, 1, 0);
    let store = Outcome::Passing(kind::STORE);
    assert_eq!(
        settle(&mut inner, &f, 0, Outcome::Passing(kind::STORE)),
        Then::Reason(3, Some((kind::STORE.0, kind::STORE.1.to_owned())))
    );
    // The same kind again, from either shard: nothing more is written.
    assert_eq!(settle(&mut inner, &f, 0, store), Then::Nothing);
    assert_eq!(
        settle(&mut inner, &f, 1, Outcome::Passing(kind::STORE)),
        Then::Nothing
    );
    // One shard passing while the other still fails writes nothing.
    assert_eq!(
        settle(&mut inner, &f, 0, Outcome::Came(Came::Landed)),
        Then::Nothing
    );
    // The last failing shard passing clears it: one write.
    assert_eq!(
        settle(&mut inner, &f, 1, Outcome::Came(Came::Idle)),
        Then::Reason(3, None)
    );
    assert_eq!(
        settle(&mut inner, &f, 1, Outcome::Came(Came::Landed)),
        Then::Nothing
    );
}

#[test]
fn a_reason_the_record_already_holds_is_cleared_by_the_next_step_that_passes() {
    let mut inner = Inner::default();
    let f = follow(7, Some("not served: past the cap"));
    inner.table.hold(Arc::clone(&f), 3, 1, 0);
    assert_eq!(
        settle(&mut inner, &f, 0, Outcome::Came(Came::Idle)),
        Then::Reason(3, None)
    );
    assert_eq!(
        settle(&mut inner, &f, 1, Outcome::Came(Came::Idle)),
        Then::Nothing
    );
}

#[test]
fn a_step_of_a_follow_no_longer_held_changes_nothing() {
    let mut inner = Inner::default();
    let (old, new) = (follow(7, None), follow(8, None));
    inner.table.hold(Arc::clone(&new), 3, 1, 0);
    assert_eq!(
        settle(&mut inner, &old, 0, Outcome::Came(Came::Landed)),
        Then::NotHeld
    );
    assert!(!drop_same(&mut inner, &old));
    assert_eq!(inner.table.shards(), 2);
}

#[test]
fn an_ended_or_failed_follow_is_dropped_and_its_memory_given_back() {
    let config = oss_mem::BudgetConfig::new(1 << 20)
        .with_pool(oss_mem::Pool::OpenIndexes, 1 << 20)
        .expect("fits");
    let budget = oss_mem::MemoryBudget::new(&config);
    let f = follow(7, None);
    for (outcome, then) in [
        (Outcome::Ended, Then::Ended),
        (
            Outcome::Failed(Why::StepFailed, "gone".to_owned()),
            Then::Failed(3, Why::StepFailed, "gone".to_owned()),
        ),
    ] {
        let mut inner = Inner::default();
        let bytes = super::Table::bytes_of(&f);
        inner.reserved = Some(
            budget
                .try_reserve(oss_mem::Pool::OpenIndexes, bytes)
                .expect("room"),
        );
        inner.table.hold(Arc::clone(&f), 3, 1, 0);
        assert_eq!(settle(&mut inner, &f, 1, outcome), then);
        assert_eq!(inner.table.shards(), 0);
        assert_eq!(
            inner.reserved.as_ref().map(oss_mem::Reservation::bytes),
            Some(0)
        );
    }
}

#[test]
fn a_shard_to_copy_waits_for_a_place_and_one_of_another_follow_is_skipped() {
    let mut inner = Inner::default();
    let f = follow(7, None);
    inner.table.hold(Arc::clone(&f), 3, 1, 0);
    assert_eq!(inner.table.pop_due(0), Some(("copy".to_owned(), 0)));
    assert_eq!(
        settle(&mut inner, &f, 0, Outcome::Copy { may_create: false }),
        Then::Nothing
    );
    // Copying, it is not polled.
    assert_eq!(inner.table.pop_due(0), Some(("copy".to_owned(), 1)));
    assert_eq!(inner.table.pop_due(u64::MAX), None);
    // No copy is built yet for it: it takes no place, and is polled again.
    assert!(next_copy(&mut inner, &tuning(), 0).is_none());
    assert_eq!(inner.copies, 0);
    assert_eq!(inner.table.pop_due(u64::MAX), Some(("copy".to_owned(), 0)));
    // A waiting shard of a follow replaced since, or of a shard no longer
    // copying, is skipped.
    inner.waiting.push_back((follow(6, None), 1, true));
    inner.waiting.push_back((Arc::clone(&f), 1, true));
    assert!(next_copy(&mut inner, &tuning(), 0).is_none());
    assert!(inner.waiting.is_empty());
    assert_eq!(inner.table.pop_due(u64::MAX), None);
}

#[test]
fn a_resumed_follow_is_another_follow_to_the_stream() {
    let f = follow(7, None);
    let resumed = Follow {
        epoch: f.epoch + 1,
        ..(*f).clone()
    };
    assert!(super::same_follow(&f, &f));
    assert!(!super::same_follow(&f, &resumed));
}
