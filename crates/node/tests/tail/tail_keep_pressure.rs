//! docs/specs/tail-keep-pressure AC-1: the keep names the shards nearing
//! its bounds and what a commit must hold to bring them back under.

#![cfg(feature = "writer")]

use oss_format::WalRecord;
use oss_node::tail_keep::{Limits, Pressed, TailKeep};

const U: &str = "uuid-a";

/// A record of `2 + digits(seq) + 10` bytes: id `d<seq>`, ten bytes of source.
fn rec(seq: i64) -> WalRecord<'static> {
    WalRecord::index(format!("d{seq}"), "0123456789".to_owned(), seq, 1, 1)
}

fn keep(shard_records: usize, shard_bytes: u64, node_bytes: u64) -> TailKeep {
    TailKeep::with_limits(Limits {
        shard_records,
        shard_bytes,
        node_bytes,
    })
}

fn pressed(uuid: &str, shard: u32, through: i64) -> Pressed {
    Pressed {
        uuid: uuid.to_owned(),
        shard,
        through,
    }
}

fn sorted(mut all: Vec<Pressed>) -> Vec<Pressed> {
    all.sort_by(|a, b| (&a.uuid, a.shard).cmp(&(&b.uuid, b.shard)));
    all
}

#[test]
fn a_shard_past_three_quarters_of_its_records_is_pressed_through_the_oldest_over() {
    let keep = keep(8, 1 << 20, 1 << 30);
    let six: Vec<_> = (1..=6).map(rec).collect();
    keep.acked(U, 0, &six, true);
    assert!(keep.pressed().is_empty(), "six of eight is three quarters");
    keep.acked(U, 0, &[rec(7), rec(8)], true);
    assert_eq!(keep.pressed(), [pressed(U, 0, 2)], "two over");
    keep.published(U, 0, 2);
    assert!(keep.pressed().is_empty(), "what it named lets go enough");
}

#[test]
fn a_shard_past_three_quarters_of_its_bytes_is_pressed_through_the_oldest_over() {
    // 12 bytes a record (seq 1 to 9): 75 bytes is three quarters of 100.
    let keep = keep(1_000, 100, 1 << 30);
    let six: Vec<_> = (1..=6).map(rec).collect();
    keep.acked(U, 3, &six, true);
    assert!(keep.pressed().is_empty(), "72 bytes");
    keep.acked(U, 3, &[rec(7)], true);
    assert_eq!(keep.pressed(), [pressed(U, 3, 1)], "84 bytes, one over");
    assert_eq!(keep.stats().dropped, 0);
}

#[test]
fn records_acknowledged_out_of_order_are_named_by_the_highest_that_must_go() {
    let keep = keep(8, 1 << 20, 1 << 30);
    let late: Vec<_> = [9, 2, 3, 4, 5, 6, 7, 8].into_iter().map(rec).collect();
    keep.acked(U, 0, &late, true);
    assert_eq!(keep.pressed(), [pressed(U, 0, 9)], "9 and 2 must go");
}

#[test]
fn a_pressed_node_names_the_largest_shards_first_through_what_brings_it_under() {
    // Three quarters of 1,000 node bytes is 750. Shards of 84 bytes (seqs
    // 1 to 7, 12 bytes each) but shard 5, of 96 (seqs 1 to 8).
    let keep = keep(1_000, 1 << 20, 1_000);
    for shard in 0..9 {
        let last = if shard == 5 { 8 } else { 7 };
        keep.acked(U, shard, &(1..=last).map(rec).collect::<Vec<_>>(), true);
    }
    assert_eq!(keep.kept_bytes(), 768);
    assert_eq!(keep.pressed(), [pressed(U, 5, 2)], "18 over: two records");
    keep.acked(U, 9, &(1..=7).map(rec).collect::<Vec<_>>(), true);
    // 852, 102 over: all of shard 5, then one record of the first of the
    // equal ones, by key.
    assert_eq!(
        sorted(keep.pressed()),
        [pressed(U, 0, 1), pressed(U, 5, 8)],
        "96 off leaves 756, still over: then 12"
    );
    keep.published(U, 5, 8);
    assert_eq!(keep.pressed(), [pressed(U, 0, 1)], "756 is still over");
    keep.published(U, 0, 1);
    assert!(keep.pressed().is_empty(), "744");
}

#[test]
fn what_shards_pressed_by_their_own_bounds_let_go_counts_toward_the_node() {
    // Four records of 12 bytes, a bound of four records: one must go.
    let roomy = keep(4, 1 << 20, 60);
    roomy.acked(U, 0, &(1..=4).map(rec).collect::<Vec<_>>(), true);
    assert_eq!(roomy.pressed(), [pressed(U, 0, 1)], "36 of 45 once it goes");
    let tight = keep(4, 1 << 20, 40);
    tight.acked(U, 0, &(1..=4).map(rec).collect::<Vec<_>>(), true);
    assert_eq!(tight.pressed(), [pressed(U, 0, 2)], "36 of 30: one more");
}

#[test]
fn a_shard_still_holding_records_through_a_number_says_so() {
    let keep = keep(8, 1 << 20, 1 << 30);
    keep.acked(U, 0, &(3..=5).map(rec).collect::<Vec<_>>(), true);
    assert!(keep.holds_through(U, 0, 3));
    assert!(!keep.holds_through(U, 0, 2));
    keep.published(U, 0, 3);
    assert!(!keep.holds_through(U, 0, 3));
    assert!(keep.holds_through(U, 0, 4));
    assert!(!keep.holds_through(U, 1, 9), "another shard");
}

#[test]
fn an_empty_or_quiet_keep_presses_nothing() {
    assert!(TailKeep::new().pressed().is_empty());
    let keep = TailKeep::new();
    keep.acked(U, 0, &(1..=100).map(rec).collect::<Vec<_>>(), true);
    assert!(keep.pressed().is_empty());
}
