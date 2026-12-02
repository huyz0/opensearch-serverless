//! The open readers: noted, forgotten, and bounded by a lookup.

use super::*;

#[test]
fn readers_are_added_and_removed_and_an_empty_shard_is_forgotten() {
    let mut open = OpenReaders::default();
    open.note("logs", 0, "r1", true);
    open.note("logs", 0, "r2", true);
    open.note("logs", 1, "r1", false);
    assert_eq!(open.readers("logs", 0), ["r1", "r2"]);
    assert_eq!(open.len(), 1, "a not-open answer adds nothing");
    open.note("logs", 0, "r1", false);
    open.note("logs", 0, "r2", false);
    assert_eq!((open.len(), open.by_use.len()), (0, 0));
}

#[test]
fn past_the_bound_the_shard_noted_longest_ago_is_forgotten() {
    let mut open = OpenReaders::default();
    for shard in 0..u32::try_from(MAX_SHARDS).expect("fits") {
        open.note("logs", shard, "r", true);
    }
    open.note("logs", 0, "r2", true);
    open.note("other", 0, "r", true);
    assert_eq!(open.len(), MAX_SHARDS);
    assert_eq!(open.evicted(), 1);
    assert!(open.readers("logs", 1).is_empty(), "the oldest went");
    assert_eq!(open.readers("logs", 0), ["r", "r2"], "noted again: kept");
    assert_eq!(open.by_use.len(), MAX_SHARDS);
}

#[test]
fn a_forgotten_reader_leaves_every_shard_and_its_empty_shards_go() {
    let mut open = OpenReaders::default();
    open.note("logs", 0, "r1", true);
    open.note("logs", 1, "r1", true);
    open.note("logs", 1, "r2", true);
    open.forget("r1");
    assert!(open.readers("logs", 0).is_empty());
    assert_eq!(open.readers("logs", 1), ["r2"]);
    assert_eq!((open.len(), open.by_use.len()), (1, 1));
}

#[test]
fn a_reminder_adds_its_reader_and_keeps_the_shards_place() {
    let mut open = OpenReaders::default();
    for shard in 0..u32::try_from(MAX_SHARDS).expect("fits") {
        open.note("logs", shard, "r", true);
    }
    open.remind("logs", 0, "r2");
    assert_eq!(open.readers("logs", 0), ["r", "r2"]);
    open.note("other", 0, "r", true);
    assert!(
        open.readers("logs", 0).is_empty(),
        "still the oldest: it went"
    );
    open.remind("logs", 0, "r3");
    assert_eq!(open.readers("logs", 0), ["r3"], "not kept: kept as new");
    assert_eq!((open.len(), open.by_use.len()), (MAX_SHARDS, MAX_SHARDS));
}
