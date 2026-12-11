//! Finite refresh claims survive a reader request's reopens.

use super::*;
use oss_transport::actions::tail::NONE;
use std::collections::VecDeque;

struct Fetches(Mutex<VecDeque<Option<FetchResponse>>>);
impl TailFetcher for Fetches {
    fn fetch(&self, _: &str, _: &FetchRequest) -> Option<FetchResponse> {
        self.0.lock().unwrap().pop_front().flatten()
    }
}
fn reply(claim: i64, grant: bool) -> Option<FetchResponse> {
    Some(FetchResponse {
        records: Vec::new(),
        subscription: if grant { 7 } else { NONE },
        complete: grant,
        claimed_through: claim,
    })
}
// docs/specs/search-learned-claim-floor AC-1
#[test]
fn learned_claims_survive_unanswered_lower_claims_and_cached_grants_but_allow_new_commits() {
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 1);
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
        reply(11, false),
        None,
        reply(1, false),
        reply(1, true),
        None,
    ]))));
    let fresh = TailFresh::new(held, fetcher, "reader".into(), Arc::new(|| 1000), true);
    let required = Cell::new(i64::MIN);
    for _ in 0..5 {
        assert!(!fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required));
        assert_eq!(required.get(), 11);
    }
    assert!(
        fresh.ensure_required("logs", "u", 0, "new-writer", 11, &|| {}, &required),
        "a published checkpoint covering the learned claim can use the existing unreachable fallback"
    );
    let unknown = Cell::new(i64::MIN);
    assert!(
        fresh.ensure_required("logs", "u", 0, "other-writer", 1, &|| {}, &unknown),
        "the original unreachable fallback remains when this search learned no claim"
    );
}

#[test]
fn ownership_release_and_visibility_changes_do_not_erase_a_learned_floor() {
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 1);
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
        reply(11, false),
        reply(i64::MAX, false),
    ]))));
    let fresh = TailFresh::new(held, fetcher, "reader".into(), Arc::new(|| 1000), true)
        .with_unowned(Arc::new(|_, _| true));
    let required = Cell::new(i64::MIN);
    assert!(!fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required));
    assert!(!fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required));
    fresh.set_mode(false, true);
    let applied = Cell::new(false);
    assert!(!fresh.ensure_required(
        "logs",
        "u",
        0,
        "writer",
        1,
        &|| applied.set(true),
        &required
    ));
    assert!(applied.get());
    assert!(fresh.ensure_required("logs", "u", 0, "writer", 11, &|| {}, &required));
}

#[test]
fn a_new_owner_cannot_replace_a_learned_floor_with_a_lower_claim() {
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 1);
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
        reply(11, false),
        None,
        reply(1, false),
    ]))));
    let fresh = TailFresh::new(held, fetcher, "reader".into(), Arc::new(|| 1000), true)
        .with_owner(Arc::new(|_, _| Some("next-owner".into())));
    let required = Cell::new(i64::MIN);
    assert!(!fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required));
    assert!(!fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required));
    assert_eq!(required.get(), 11);
}

#[test]
fn a_cached_grant_below_a_learned_floor_is_renewed_before_serving() {
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 1);
    held.answered(
        "u",
        0,
        "writer",
        oss_transport::actions::tail::NEW,
        1000,
        &reply(1, true).unwrap(),
    );
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
        reply(11, false),
        reply(11, true),
    ]))));
    let fresh = TailFresh::new(
        held.clone(),
        fetcher.clone(),
        "reader".into(),
        Arc::new(|| 1000),
        true,
    );
    let required = Cell::new(i64::MIN);
    assert!(!fresh.ensure_required("logs", "u", 0, "other-writer", 1, &|| {}, &required));
    assert_eq!(required.get(), 11);
    assert!(
        held.granted("u", 0, "writer", 1000),
        "the previous owner's cached grant still exists"
    );
    assert!(
        fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required),
        "a renewed complete grant can cover the learned floor without publishing"
    );
    assert!(
        fetcher.0.lock().unwrap().is_empty(),
        "the older cached grant alone cannot cover the floor"
    );
    assert_eq!(fresh.counts(), (2, 1, 0));
}

#[test]
fn a_concurrent_grant_at_the_floor_avoids_an_extra_fetch() {
    use std::sync::atomic::AtomicUsize;
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 11);
    let calls = AtomicUsize::new(0);
    let arriving = held.clone();
    // Deliver another request's grant between the unlocked cache lookup and
    // the lookup serialized with freshness fetches. Keep logical time fixed.
    let clock = Arc::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            arriving.answered(
                "u",
                0,
                "writer",
                oss_transport::actions::tail::NEW,
                1000,
                &reply(11, true).unwrap(),
            );
        }
        1000
    });
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([None]))));
    let fresh = TailFresh::new(held, fetcher.clone(), "reader".into(), clock, true);
    assert!(fresh.ensure_required("logs", "u", 0, "writer", 11, &|| {}, &Cell::new(11)));
    assert_eq!(
        fresh.counts(),
        (0, 0, 0),
        "the concurrent grant satisfies this request without a transport call"
    );
    assert_eq!(fetcher.0.lock().unwrap().len(), 1);
}

#[test]
fn a_concurrent_grant_invalidated_by_apply_keeps_the_covering_commit_fallback() {
    use std::sync::atomic::AtomicUsize;
    for floor in [10, 11] {
        let held = Arc::new(TailHeld::new());
        held.track("u", 0, 11);
        let calls = AtomicUsize::new(0);
        let arriving = held.clone();
        let clock = Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                arriving.answered(
                    "u",
                    0,
                    "writer",
                    oss_transport::actions::tail::NEW,
                    1000,
                    &reply(11, true).unwrap(),
                );
            }
            1000
        });
        let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([None]))));
        let fresh = TailFresh::new(held.clone(), fetcher.clone(), "reader".into(), clock, true);
        assert!(
            fresh.ensure_required(
                "logs",
                "u",
                0,
                "writer",
                11,
                &|| held.skipped("u", 0),
                &Cell::new(floor)
            ),
            "the published commit covers the learned floor even after the engine invalidates the concurrent grant and CHECK gets no answer"
        );
        assert!(
            fetcher.0.lock().unwrap().is_empty(),
            "the invalid grant requires CHECK"
        );
        assert_eq!(fresh.counts(), (0, 0, 1));
    }
}

#[test]
fn supplemental_checks_learn_finite_claims_without_treating_release_as_a_checkpoint() {
    use std::sync::atomic::AtomicUsize;
    for claim in [11, i64::MAX] {
        let held = Arc::new(TailHeld::new());
        held.track("u", 0, 1);
        let calls = AtomicUsize::new(0);
        let arriving = held.clone();
        let clock = Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                arriving.answered(
                    "u",
                    0,
                    "writer",
                    oss_transport::actions::tail::NEW,
                    1000,
                    &reply(1, true).unwrap(),
                );
            }
            1000
        });
        let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
            reply(claim, false),
            None,
        ]))));
        let fresh = TailFresh::new(held.clone(), fetcher, "reader".into(), clock, true)
            .with_unowned(Arc::new(|_, _| true));
        let required = Cell::new(1);
        let released = claim == i64::MAX;
        assert_eq!(
            fresh.ensure_required(
                "logs",
                "u",
                0,
                "writer",
                1,
                &|| held.skipped("u", 0),
                &required
            ),
            released
        );
        assert_eq!(required.get(), if released { 1 } else { 11 });
        assert_eq!(
            fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required),
            released,
            "an unanswered follow-up cannot forget the finite supplemental CHECK claim"
        );
    }
}

// docs/specs/search-profile-peers AC-3: the ask a search makes to a writer
// is the search's own leg, and one with no tally adds nothing.
#[test]
fn the_ask_to_a_writer_is_a_leg_of_the_search_that_waits_on_it() {
    let held = Arc::new(TailHeld::new());
    held.track("u", 0, 1);
    let fetcher = Arc::new(Fetches(Mutex::new(VecDeque::from([
        reply(1, false),
        reply(1, false),
    ]))));
    let fresh = TailFresh::new(held, fetcher, "reader".into(), Arc::new(|| 1000), true);
    let required = Cell::new(i64::MIN);
    let _ = fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required);
    let cost = oss_blob::cost::RequestCost::new();
    {
        let _scope = oss_blob::cost::enter(Some(Arc::clone(&cost)));
        let _ = fresh.ensure_required("logs", "u", 0, "writer", 1, &|| {}, &required);
    }
    let legs = cost.peer_legs();
    assert_eq!(legs.len(), 1);
    assert_eq!((legs[0].0.as_str(), legs[0].1), ("writer", 1));
}
