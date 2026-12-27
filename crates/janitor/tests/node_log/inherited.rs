//! A live node's inherited epochs judged without descriptors
//! (docs/specs/stock-log-upkeep AC-2).

use std::collections::{BTreeMap, HashMap};

use oss_format::ShardKey;
use oss_janitor::node_log::{Committed, settled_by_proof};

use super::{DEAD, Fenced, Published, Rig};

/// A log naming `uuid`'s shard 0 of `logs`, holding up to `held`.
fn log(uuid: &str, held: i64) -> Fenced {
    Fenced(
        vec![ShardKey::new(uuid, 0, Some("logs"))],
        HashMap::from([((uuid.to_owned(), 0), held)]),
        BTreeMap::new(),
    )
}

fn settled(rig: &Rig, log: &Fenced, commits: &Published, deleted: bool) -> bool {
    let earlier = |head: &oss_format::ShardHead| {
        head.owner_node_id.as_deref() == Some(DEAD)
            && head.owner_ephemeral_id.as_deref() != Some("e-now")
    };
    settled_by_proof(log, &rig.heads, commits, &|_| deleted, &earlier).expect("reads")
}

fn committed(uuid: &str, c: Committed) -> Published {
    Published(HashMap::from([((uuid.to_owned(), 0), c)]), HashMap::new())
}

#[test]
fn a_commit_past_the_log_settles_it_whatever_the_state_says() {
    let rig = Rig::new();
    assert!(settled(
        &rig,
        &log("u1", 10),
        &committed("u1", Committed::Commit(Some(10))),
        false
    ));
    assert!(!settled(
        &rig,
        &log("u1", 10),
        &committed("u1", Committed::Commit(Some(9))),
        false
    ));
    assert!(!settled(
        &rig,
        &log("u1", 10),
        &committed("u1", Committed::Commit(None)),
        false
    ));
}

#[test]
fn an_index_with_no_descriptor_and_no_proof_of_deletion_keeps_the_log() {
    // No descriptor exists in the rig for `logs`: the janitor's rule would
    // call it deleted; this one does not.
    let rig = Rig::new();
    assert!(!settled(&rig, &log("u1", 10), &Published::default(), false));
    assert!(
        settled(&rig, &log("u1", 10), &Published::default(), true),
        "deleted on proof"
    );
}

#[test]
fn a_head_an_earlier_process_holds_waits_even_for_a_deleted_index() {
    let rig = Rig::new();
    rig.heads
        .acquire("logs", 0, DEAD, "e-before", Some("u1"))
        .unwrap();
    assert!(!settled(&rig, &log("u1", 10), &Published::default(), true));
    // The commit still settles it: nothing the takeover replays is lost.
    assert!(settled(
        &rig,
        &log("u1", 10),
        &committed("u1", Committed::Commit(Some(10))),
        false
    ));
}

#[test]
fn a_head_this_process_or_another_node_holds_is_judged_by_proof() {
    let rig = Rig::new();
    rig.heads
        .acquire("logs", 0, DEAD, "e-now", Some("u1"))
        .unwrap();
    assert!(settled(&rig, &log("u1", 10), &Published::default(), true));
    assert!(!settled(&rig, &log("u1", 10), &Published::default(), false));
}

#[test]
fn a_log_holding_nothing_of_a_shard_or_naming_no_index_is_judged_so() {
    let rig = Rig::new();
    assert!(settled(&rig, &log("u1", -1), &Published::default(), false));
    let unnamed = Fenced(
        vec![ShardKey::new("u9", 0, None::<&str>)],
        HashMap::from([(("u9".to_owned(), 0), 3)]),
        BTreeMap::new(),
    );
    assert!(!settled(&rig, &unnamed, &Published::default(), true));
}
