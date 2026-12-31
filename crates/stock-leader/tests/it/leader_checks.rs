use oss_stock_coordination::settings::CheckSettings;
use oss_stock_coordination::wire::node_text;
use oss_stock_leader::{CheckAnswer, CheckId, LeaderEffect, LeaderSettings};

use crate::leader_routing::{Calls, taken};
use crate::leader_sim::{L, Setup, TERM, checked_leader, join, peer, settle};

/// The follower checks among `effects`: id, node and term.
fn checks(effects: &[LeaderEffect<u32>]) -> Vec<(CheckId, String, i64, u64)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::FollowerCheck {
                id,
                to,
                term,
                timeout_ms,
            } => Some((*id, to.id.clone(), *term, *timeout_ms)),
            _ => None,
        })
        .collect()
}

fn polled(l: &mut L) -> Vec<LeaderEffect<u32>> {
    std::iter::from_fn(|| l.poll()).collect()
}

/// A leader over `d0` and `d1`, its allocator recording, with the
/// checks of both polled.
fn checked() -> (L, Calls, CheckId, CheckId) {
    let calls = Calls::default();
    let mut l = checked_leader(Setup {
        nodes: vec![peer("d0", false), peer("d1", false)],
        allocator: Box::new(crate::leader_routing::Marking::new(&calls)),
        ..Setup::default()
    });
    let first = checks(&polled(&mut l));
    let id = |node: &str| {
        first
            .iter()
            .find(|c| c.1 == node)
            .map(|c| c.0)
            .expect("checked")
    };
    let (d0, d1) = (id("d0"), id("d1"));
    (l, calls, d0, d1)
}

#[test]
fn the_nodes_handed_over_are_checked_at_once_managers_first() {
    let mut l = checked_leader(Setup {
        nodes: vec![peer("d0", false), peer("j1", true)],
        ..Setup::default()
    });
    let seen = polled(&mut l);
    let sent: Vec<_> = checks(&seen)
        .into_iter()
        .map(|(_, to, term, timeout)| (to, term, timeout))
        .collect();
    assert_eq!(
        sent,
        [
            ("j1".to_owned(), TERM, 10_000),
            ("d0".to_owned(), TERM, 10_000)
        ]
    );
}

#[test]
fn an_answered_check_is_sent_again_an_interval_later() {
    let (mut l, _calls, d0, _d1) = checked();
    l.follower_check_answered(d0, CheckAnswer::Ok, 50);
    assert_eq!(l.next_wake_ms(), Some(1_050));
    l.wake(1_049);
    assert!(checks(&polled(&mut l)).is_empty());
    l.wake(1_050);
    let again = checks(&polled(&mut l));
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, "d0");
    assert_ne!(again[0].0, d0, "a new check");
}

#[test]
fn an_unreachable_node_is_removed_as_disconnected() {
    let (mut l, calls, d0, _d1) = checked();
    l.follower_check_answered(d0, CheckAnswer::Unreachable, 10);
    let _ = settle(&mut l, 10, &[]);
    assert!(!l.state().nodes.nodes.contains_key("d0"));
    let made = taken(&calls);
    assert_eq!(
        made,
        [format!(
            "disassociate d1,rust [{} reason: disconnected]",
            node_text(&peer("d0", false))
        )]
    );
}

#[test]
fn a_node_failing_the_retry_count_in_a_row_is_removed() {
    let (mut l, calls, mut d0, _d1) = checked();
    for now in [10, 1_020] {
        l.follower_check_answered(d0, CheckAnswer::Failed, now);
        l.wake(now + 1_000);
        d0 = checks(&polled(&mut l))[0].0;
    }
    assert!(l.state().nodes.nodes.contains_key("d0"), "two failures");
    l.follower_check_answered(d0, CheckAnswer::Failed, 2_030);
    let _ = settle(&mut l, 2_030, &[]);
    assert!(!l.state().nodes.nodes.contains_key("d0"));
    assert!(taken(&calls)[0].contains("followers check retry count exceeded"));
}

#[test]
fn a_dropped_connection_removes_the_node() {
    let (mut l, calls, _d0, _d1) = checked();
    l.disconnected(&peer("d1", false), 5);
    let _ = settle(&mut l, 5, &[]);
    assert!(!l.state().nodes.nodes.contains_key("d1"));
    assert!(taken(&calls)[0].contains("reason: disconnected"));
}

#[test]
fn a_joined_node_is_checked_once_its_publication_starts() {
    let mut l = crate::leader_sim::leader(Setup::default());
    let seen = join(&mut l, &peer("d1", false), 1, 0);
    let sent: Vec<_> = checks(&seen).into_iter().map(|c| c.1).collect();
    assert_eq!(sent, ["d1"]);
    let first_publish = seen
        .iter()
        .position(|e| matches!(e, LeaderEffect::Publish { .. }));
    let first_check = seen
        .iter()
        .position(|e| matches!(e, LeaderEffect::FollowerCheck { .. }));
    assert!(
        first_check < first_publish,
        "checked as the publication starts"
    );
}

#[test]
fn a_node_not_applying_a_publication_a_time_out_after_it_completed_is_removed() {
    let (mut l, calls, _d0, _d1) = checked();
    l.reroute("first", oss_stock_leader::Priority::Normal, 0);
    // d1 never answers: the publication completes at its time-out.
    let _ = settle(&mut l, 0, &["d1"]);
    l.wake(30_000);
    let _ = settle(&mut l, 30_000, &[]);
    let _ = taken(&calls);
    l.wake(119_999);
    let _ = settle(&mut l, 119_999, &[]);
    assert!(l.state().nodes.nodes.contains_key("d1"));
    l.wake(120_000);
    let _ = settle(&mut l, 120_000, &[]);
    assert!(!l.state().nodes.nodes.contains_key("d1"));
    assert!(l.state().nodes.nodes.contains_key("d0"), "d0 applied it");
    assert!(taken(&calls)[0].contains("reason: lagging"));
}

#[test]
fn checks_and_lag_follow_new_settings_but_not_the_retry_count() {
    let (mut l, calls, d0, _d1) = checked();
    l.set_settings(LeaderSettings {
        follower_check: CheckSettings {
            interval: 200,
            timeout: 700,
            retry_count: 1,
        },
        lag_timeout_ms: 5_000,
        ..LeaderSettings::default()
    });
    l.follower_check_answered(d0, CheckAnswer::Failed, 0);
    assert!(
        l.state().nodes.nodes.contains_key("d0"),
        "the retry count stays 3"
    );
    assert_eq!(l.next_wake_ms(), Some(200));
    l.wake(200);
    let again = checks(&polled(&mut l));
    assert_eq!(again[0].3, 700);
    // d1 never applies the next publication: lagging 5 s after it ends.
    l.reroute("first", oss_stock_leader::Priority::Normal, 300);
    let _ = settle(&mut l, 300, &["d1"]);
    l.wake(30_300);
    let _ = settle(&mut l, 30_300, &[]);
    let _ = taken(&calls);
    l.wake(35_299);
    assert!(l.state().nodes.nodes.contains_key("d1"));
    l.wake(35_300);
    let _ = settle(&mut l, 35_300, &[]);
    assert!(!l.state().nodes.nodes.contains_key("d1"));
}

#[test]
fn an_unhealthy_node_is_removed_and_a_late_answer_for_it_changes_nothing() {
    let (mut l, calls, d0, _d1) = checked();
    l.follower_check_answered(d0, CheckAnswer::Unhealthy, 10);
    let _ = settle(&mut l, 10, &[]);
    assert!(taken(&calls)[0].contains("reason: health check failed"));
    l.follower_check_answered(d0, CheckAnswer::Unreachable, 20);
    assert!(polled(&mut l).is_empty());
    assert!(taken(&calls).is_empty());
}

#[test]
fn a_joining_node_failing_before_its_state_is_applied_is_removed() {
    let mut l = crate::leader_sim::leader(Setup::default());
    let d1 = peer("d1", false);
    assert!(
        l.join_request(crate::leader_sim::join_request(&d1), 1, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("the joiner validates first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    // The join's publication goes out, d1 checked from its start; d1
    // fails before the state is applied.
    let mut check = None;
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        if let LeaderEffect::FollowerCheck { id, .. } = &effect {
            check = Some(*id);
        }
        seen.push(effect);
    }
    l.follower_check_answered(check.expect("d1 checked"), CheckAnswer::Unreachable, 1);
    for effect in seen {
        if let LeaderEffect::Publish { to, version, .. } = effect {
            let term = l.coordination().current_term();
            let response = crate::leader_sim::accepted(term, version, None);
            l.publish_response(&to, version, response, 2);
        }
    }
    let _ = settle(&mut l, 2, &[]);
    assert!(
        !l.state().nodes.nodes.contains_key("d1"),
        "removed after its join"
    );
    assert!(l.state().version > 7);
}

#[test]
fn a_failed_node_is_left_out_of_the_next_publication() {
    let calls = Calls::default();
    let mut l = checked_leader(Setup {
        nodes: vec![peer("d0", false), peer("d1", false)],
        allocator: Box::new(crate::leader_routing::Marking::new(&calls)),
        limit: 1,
        ..Setup::default()
    });
    let first = checks(&polled(&mut l));
    let d0 = first.iter().find(|c| c.1 == "d0").map(|c| c.0).expect("d0");
    // A reroute in flight, d1 silent, another queued: the queue is full.
    l.reroute("x", oss_stock_leader::Priority::Normal, 0);
    let _ = settle(&mut l, 0, &["d1"]);
    l.reroute("y", oss_stock_leader::Priority::Normal, 0);
    // d0 fails: its removal is held.
    l.follower_check_answered(d0, CheckAnswer::Unhealthy, 1);
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    let sent_to = |version: i64| -> Vec<String> {
        seen.iter()
            .filter_map(|e| match e {
                LeaderEffect::Publish { to, version: v, .. } if *v == version => {
                    Some(to.id.clone())
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(sent_to(8), ["d1"], "d0 failed: left out");
    assert!(!l.state().nodes.nodes.contains_key("d0"), "then removed");
}

#[test]
fn stepping_down_stops_every_check() {
    let (mut l, calls, d0, _d1) = checked();
    l.step_down("a later term");
    l.follower_check_answered(d0, CheckAnswer::Unreachable, 10);
    l.disconnected(&peer("d1", false), 10);
    assert_eq!(l.next_wake_ms(), None);
    assert!(taken(&calls).is_empty());
    assert!(
        polled(&mut l)
            .iter()
            .all(|e| !matches!(e, LeaderEffect::FollowerCheck { .. }))
    );
}
