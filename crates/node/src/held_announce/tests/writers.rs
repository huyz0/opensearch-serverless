//! Reminders, the shards a reader does not send, and who counts as a writer.

use super::*;

#[test]
fn each_writer_is_reminded_of_its_shards_without_commits_on_a_slow_beat() {
    let rig = rig(&[writer("w1", "a"), writer("w2", "b")], 8);
    rig.pass(0);
    let told = sent_by_owner(&rig.link.drain());
    rig.open.taken();
    let remind = u64::try_from(REMIND_EVERY.as_millis()).expect("fits");
    assert_eq!(rig.pass(remind - 1), 0);
    assert_eq!(rig.pass(remind), 2);
    let sent = rig.link.drain();
    assert_eq!(sent_by_owner(&sent), told);
    assert!(sent.iter().all(|s| !s.2), "a reminder asks for no commits");
    assert!(rig.open.taken().is_empty());
    assert_eq!(rig.pass(remind + 1_000), 0);
    assert_eq!(rig.pass(2 * remind), 2, "and again a beat later");
}

#[test]
fn a_shard_this_node_writes_is_not_sent_and_one_closed_past_a_reminder_is_told_again() {
    let rig = rig(&[], 0);
    rig.fleet.set(vec![node("r", "re", &["ingest", "search"])]);
    rig.open.set(vec![shard("logs", 0)]);
    assert_eq!(rig.pass(0), 0, "its own writer pushes to it directly");
    rig.fleet.set(vec![writer("w1", "a"), reader()]);
    assert_eq!(rig.pass(1_000), 1);
    rig.open.set(Vec::new());
    assert_eq!(rig.pass(2_000), 0);
    rig.open.set(vec![shard("logs", 0)]);
    assert_eq!(rig.pass(3_000), 0, "reopened before a reminder: still told");
    rig.open.set(Vec::new());
    let remind = u64::try_from(REMIND_EVERY.as_millis()).expect("fits");
    assert_eq!(rig.pass(remind), 0, "the reminder forgets the closed shard");
    rig.open.set(vec![shard("logs", 0)]);
    assert_eq!(rig.pass(remind + 1_000), 1);
    assert!(
        rig.link.drain().last().expect("sent").2,
        "told afresh, with commits"
    );
}

#[test]
fn an_index_made_again_under_its_name_is_told_again() {
    let rig = rig(&[writer("w1", "a")], 1);
    rig.pass(0);
    let mut again = shard("logs", 0);
    again.index_uuid = "another".to_owned();
    rig.open.set(vec![again]);
    assert_eq!(rig.pass(1_000), 1);
}

#[test]
fn a_revoked_departed_or_reading_only_node_is_no_writer() {
    let mut revoked = writer("w2", "b");
    revoked.revoked = true;
    let gone = Arc::new(Departed::default());
    gone.mark("w3", "c");
    let fleet = Fleet::default();
    fleet.set(vec![
        writer("w1", "a"),
        revoked,
        writer("w3", "c"),
        node("w4", "d", &["search"]),
    ]);
    let open = Open::default();
    open.set((0..8).map(|n| shard("logs", n)).collect());
    let link = Link::default();
    let announcer =
        HeldAnnouncer::new(fleet, open, link.clone(), "r").with_departed(Arc::clone(&gone));
    assert_eq!(announcer.pass(Instant::now()), 1);
    let sent = link.drain();
    assert_eq!(sent[0].0, "w1");
    assert_eq!(sent[0].3.len(), 8);
}

#[test]
fn no_writer_means_nothing_is_sent_and_more_shards_than_a_request_takes_are_split() {
    let rig = rig(&[], 3);
    assert_eq!(rig.pass(0), 0);
    let count = i32::try_from(MAX_HELD_SHARDS).expect("fits") + 1;
    rig.open.set((0..count).map(|n| shard("logs", n)).collect());
    rig.fleet.set(vec![writer("w1", "a"), reader()]);
    assert_eq!(rig.pass(1_000), 2);
    let mut sizes: Vec<usize> = rig.link.drain().iter().map(|s| s.3.len()).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [1, MAX_HELD_SHARDS]);
}

#[test]
fn while_a_writer_waits_a_pass_with_nothing_else_changed_reads_nothing() {
    let rig = rig(&[writer("w1", "a")], 4);
    rig.link.set(Reply::Lost);
    assert_eq!(rig.pass(0), 1);
    let reads = rig.open.reads.load(Ordering::Relaxed);
    for millis in [100, 500, 900] {
        assert_eq!(rig.pass(millis), 0);
    }
    assert_eq!(rig.open.reads.load(Ordering::Relaxed), reads);
    assert_eq!(rig.pass(1_000), 1, "due again");
}
