//! The full leader's gateway fetches and delayed reroutes on the node.

use std::sync::Arc;

use oss_stock_allocation::{Fetch, FetchKind};
use oss_stock_coordination::CallFailure;
use oss_stock_wire::gateway::actions::STARTED_SHARDS_BATCH;
use oss_transport::exception::RemoteException;

use super::super::admit::stayed;
use super::super::{Rig, sent};
use super::{data, joined, shard, timeout_of};

#[test]
fn a_fetch_goes_out_with_its_deadline_and_a_fetch_to_a_gone_node_fails_at_once() {
    let mut rig = stayed("lead-fetch");
    let d1 = data("d1", 19311);
    let _ = joined(&mut rig, &d1);
    let fetch = |node: &str| Fetch {
        node: node.into(),
        kind: FetchKind::Started,
        batch: "b".into(),
        round: 1,
        shards: Arc::from(vec![(shard(), String::new())]),
    };
    {
        let lead = rig.stand.lead.as_ref().unwrap();
        let mut allocation = lead.allocation.lock().unwrap();
        allocation.queue_fetch(fetch("d1"));
        allocation.queue_fetch(fetch("gone"));
    }
    rig.stand.tick(&mut rig.follower, rig.now);
    let outs = rig.outs();
    let fetches = sent(&outs, STARTED_SHARDS_BATCH);
    assert_eq!(fetches.len(), 1, "only to a node of the state: {outs:?}");
    assert_eq!(
        timeout_of(&outs, fetches[0]),
        Some(std::time::Duration::from_secs(30))
    );
    let out_now = |rig: &Rig| {
        let lead = rig.stand.lead.as_ref().unwrap();
        lead.allocation.lock().unwrap().gateway_load().0
    };
    assert_eq!(out_now(&rig), 1, "the gone node's slot is free");
    rig.stand.answered(
        &mut rig.follower,
        rig.now,
        fetches[0],
        Err(CallFailure::TimedOut),
    );
    assert_eq!(out_now(&rig), 0, "answered, its slot is free");
    rig.outs();
}

#[test]
fn a_fetch_failure_the_node_answered_is_read_for_retrying() {
    let mut rig = stayed("lead-fetch-failed");
    let d1 = data("d1", 19311);
    let _ = joined(&mut rig, &d1);
    {
        let lead = rig.stand.lead.as_ref().unwrap();
        lead.allocation.lock().unwrap().queue_fetch(Fetch {
            node: "d1".into(),
            kind: FetchKind::Started,
            batch: "b".into(),
            round: 1,
            shards: Arc::from(vec![(shard(), String::new())]),
        });
    }
    rig.stand.tick(&mut rig.follower, rig.now);
    let fetches = sent(&rig.outs(), STARTED_SHARDS_BATCH);
    let cause = RemoteException::rejected("busy");
    rig.stand.answered_from(
        &mut rig.follower,
        rig.now,
        fetches[0],
        (Err(CallFailure::TimedOut), Some(&cause)),
    );
    let lead = rig.stand.lead.as_ref().unwrap();
    assert_eq!(lead.allocation.lock().unwrap().gateway_load().0, 0);
}

#[test]
fn a_fetch_answer_that_does_not_read_frees_its_slot() {
    let mut rig = stayed("lead-fetch-garbage");
    let _ = joined(&mut rig, &data("d1", 19311));
    {
        let lead = rig.stand.lead.as_ref().unwrap();
        lead.allocation.lock().unwrap().queue_fetch(Fetch {
            node: "d1".into(),
            kind: FetchKind::Started,
            batch: "b".into(),
            round: 1,
            shards: Arc::from(vec![(shard(), String::new())]),
        });
    }
    rig.stand.tick(&mut rig.follower, rig.now);
    let fetches = sent(&rig.outs(), STARTED_SHARDS_BATCH);
    rig.answer(fetches[0], vec![1, 2, 3]);
    let lead = rig.stand.lead.as_ref().unwrap();
    assert_eq!(lead.allocation.lock().unwrap().gateway_load().0, 0);
}

#[test]
fn delayed_copies_reroute_when_due_and_are_timed_again_once_idle() {
    let mut rig = stayed("lead-delayed");
    rig.stand.lead.as_mut().unwrap().delayed_at = Some(rig.now + 5);
    assert_eq!(rig.stand.next_wake(), Some(rig.now + 5));
    rig.now += 5;
    rig.stand.tick(&mut rig.follower, rig.now);
    let lead = rig.stand.lead.as_ref().unwrap();
    assert!(!lead.recheck, "the reroute ran and the leader is idle");
    assert_eq!(lead.delayed_at, None, "no delayed copy left to time");
    assert_eq!(rig.stand.next_wake(), None);
}
