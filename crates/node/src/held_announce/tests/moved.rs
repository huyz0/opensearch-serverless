//! A shard held off its placement: a writer's answer names its holder, and
//! the reader tells the holder instead, until the holder knows nothing of
//! it or leaves.

use super::*;

/// The writer write routing names for shard 0 of `logs` among w1 and w2,
/// and the other one.
fn routed_and_other() -> (&'static str, &'static str) {
    match owner(ShardKey::new("logs", 0), ["w1", "w2"]) {
        Some("w1") => ("w1", "w2"),
        _ => ("w2", "w1"),
    }
}

fn two_writers() -> Vec<NodeLease> {
    vec![writer("w1", "a"), writer("w2", "b")]
}

/// The writers sent to, in order, with whether each asked for commits.
fn sent_to(rig: &Rig) -> Vec<(String, bool)> {
    rig.link
        .drain()
        .into_iter()
        .map(|(node, _, commits, _)| (node, commits))
        .collect()
}

#[test]
fn a_shard_another_node_holds_is_told_to_that_node_and_reminded_there() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    assert_eq!(rig.pass(0), 1);
    assert_eq!(sent_to(&rig), [(routed.to_owned(), true)]);
    // The next pass tells the holder, asking for its commit.
    assert_eq!(rig.pass(1_000), 1);
    assert_eq!(sent_to(&rig), [(holder.to_owned(), true)]);
    assert!(
        rig.open
            .taken()
            .iter()
            .any(|(_, c)| c.ends_with(format!("@{holder}").as_bytes())),
        "the holder's commit is taken"
    );
    assert_eq!(rig.pass(2_000), 0, "nothing new: nothing sent");
    // The reminder goes to the holder alone.
    assert_eq!(rig.pass(61_000), 1);
    assert_eq!(sent_to(&rig), [(holder.to_owned(), false)]);
}

#[test]
fn a_holder_that_knows_nothing_of_the_shard_sends_it_back_to_the_routed_writer() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.pass(0);
    rig.pass(1_000);
    rig.link.drain();
    rig.link.says(holder, 0, Place::Unknown);
    rig.link.says(routed, 0, Place::Unknown);
    assert_eq!(rig.pass(61_000), 1, "the reminder");
    assert_eq!(sent_to(&rig), [(holder.to_owned(), false)]);
    assert_eq!(rig.pass(62_000), 1);
    assert_eq!(
        sent_to(&rig),
        [(routed.to_owned(), true)],
        "told afresh to the writer write routing names"
    );
    assert_eq!(rig.pass(63_000), 0, "and it stays there");
}

#[test]
fn a_hint_naming_this_node_the_answering_node_or_no_writer_is_not_followed() {
    let (routed, _) = routed_and_other();
    for named in ["r", routed, "nobody"] {
        let rig = rig(&two_writers(), 1);
        rig.link.says(routed, 0, Place::Moved(named.into()));
        assert_eq!(rig.pass(0), 1);
        let reads = rig.open.reads.load(Ordering::Relaxed);
        assert_eq!(rig.pass(1_000), 0, "{named}");
        assert_eq!(
            rig.open.reads.load(Ordering::Relaxed),
            reads,
            "{named}: nothing is left to tell, so the open set is not read"
        );
    }
}

#[test]
fn two_writers_naming_each_other_are_followed_three_times_then_not_until_the_reminder() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.link.says(holder, 0, Place::Moved(routed.into()));
    let sends: Vec<usize> = (0..6).map(|i| rig.pass(i * 1_000)).collect();
    assert_eq!(sends, [1, 1, 1, 1, 0, 0]);
    // The reminder lets the shard follow hints again.
    assert_eq!(rig.pass(61_000), 1);
    assert_eq!(rig.pass(62_000), 1);
}

#[test]
fn a_holder_that_leaves_sends_the_shard_back_to_the_routed_writer() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.pass(0);
    rig.pass(1_000);
    rig.link.drain();
    let ephemeral = if routed == "w1" { "a" } else { "b" };
    rig.fleet.set(vec![writer(routed, ephemeral), reader()]);
    assert_eq!(rig.pass(2_000), 1);
    assert_eq!(sent_to(&rig), [(routed.to_owned(), true)]);
    // Back, it is not told the shard again: the hint went when it left.
    rig.fleet
        .set(two_writers().into_iter().chain([reader()]).collect());
    rig.link.says(routed, 0, Place::Held);
    rig.pass(3_000);
    assert!(
        sent_to(&rig).iter().all(|(node, _)| node != holder),
        "the old hint is not followed"
    );
}

#[test]
fn a_holder_still_writing_keeps_the_shard_when_another_writer_joins() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.pass(0);
    rig.pass(1_000);
    rig.link.drain();
    let mut fleet = two_writers();
    fleet.push(writer("w3", "c"));
    fleet.push(reader());
    rig.fleet.set(fleet);
    assert_eq!(rig.pass(2_000), 0, "the holder was told already");
}

#[test]
fn a_routed_writer_that_keeps_naming_a_holder_that_knows_nothing_stops_being_asked() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.link.says(holder, 0, Place::Unknown);
    let sends: Vec<usize> = (0..10).map(|i| rig.pass(i * 1_000)).collect();
    // Three hints followed, each answered not known, and the routed writer
    // told afresh after the last: then quiet until the reminder.
    assert_eq!(sends, [1, 1, 1, 1, 1, 1, 1, 0, 0, 0]);
    let quiet: usize = (10..60).map(|i| rig.pass(i * 1_000)).sum();
    assert_eq!(quiet, 0);
}

#[test]
fn a_hint_for_an_index_made_again_under_its_name_is_not_followed() {
    let (routed, holder) = routed_and_other();
    let rig = rig(&two_writers(), 1);
    rig.link.says(routed, 0, Place::Moved(holder.into()));
    rig.pass(0);
    rig.pass(1_000);
    rig.link.drain();
    let mut again = shard("logs", 0);
    again.index_uuid = "logs-uuid-2".into();
    rig.open.set(vec![again]);
    rig.link.says(routed, 0, Place::Held);
    rig.pass(2_000);
    assert_eq!(
        sent_to(&rig),
        [(routed.to_owned(), true)],
        "the new index is told to the routed writer"
    );
}
