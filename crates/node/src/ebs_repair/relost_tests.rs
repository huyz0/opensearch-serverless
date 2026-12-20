//! docs/specs/ebs-accept EA-vi design: the lines a start drops of indices
//! on node disks are copied up again until kept or gone.

// ARITH: test counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashMap;
use std::sync::Mutex;

use super::*;
use crate::ebs_repair::RepairStats;

/// A copy whose indices and answers the test sets; it counts its calls.
#[derive(Default)]
struct Fake {
    /// By index: on node disks, or `None` for a failed read.
    modes: HashMap<String, Option<bool>>,
    /// Answers by shard, taken in turn; past the end, `Kept`.
    answers: Mutex<HashMap<String, Vec<Result<Copied, &'static str>>>>,
    facts: Mutex<u32>,
    copies: Mutex<Vec<String>>,
    /// Times its cached descriptors were let go.
    forgets: Mutex<u32>,
}

impl ShardCopy for Fake {
    fn index_facts(&self, index: &str) -> Result<(Option<u64>, bool), String> {
        *self.facts.lock().unwrap() += 1;
        match self.modes.get(index).copied().flatten() {
            Some(on) => Ok((None, on)),
            None if self.modes.contains_key(index) => Err("unread".to_owned()),
            None => Ok((None, false)),
        }
    }

    fn copy_up(&self, _index: &str, shard: &str) -> Result<Copied, &'static str> {
        self.copies.lock().unwrap().push(shard.to_owned());
        let mut answers = self.answers.lock().unwrap();
        let next = answers.get_mut(shard).filter(|a| !a.is_empty());
        next.map_or(Ok(Copied::Kept), |a| a.remove(0))
    }

    fn walk_started(&self) {
        *self.forgets.lock().unwrap() += 1;
    }
}

fn fake(modes: &[(&str, Option<bool>)]) -> Arc<Fake> {
    Arc::new(Fake {
        modes: modes.iter().map(|(i, m)| ((*i).to_owned(), *m)).collect(),
        ..Fake::default()
    })
}

fn line(shard: &str, index: Option<&str>) -> String {
    oss_format::holding_line(shard, index)
}

#[test]
fn lines_on_node_disks_are_copied_up_and_hybrid_or_unnamed_ones_need_nothing() {
    let copy = fake(&[("logs", Some(true)), ("hot", Some(false))]);
    let relost = Relost::new(Arc::clone(&copy) as Arc<dyn ShardCopy>);
    relost.add(
        &[
            line("u1/0", Some("logs")),
            line("u2/0", Some("hot")),
            line("u3/0", None),
        ],
        0,
    );
    assert_eq!(relost.stats().waiting, 2);
    assert_eq!(relost.stats().unnamed, 1);
    relost.tick(0);
    let stats = relost.stats();
    assert_eq!((stats.waiting, stats.kept, stats.hybrid), (0, 1, 1));
    assert_eq!(*copy.copies.lock().unwrap(), vec!["u1/0".to_owned()]);
    // Nothing waits: a tick asks nothing.
    let facts = *copy.facts.lock().unwrap();
    relost.tick(1_000_000);
    assert_eq!(*copy.facts.lock().unwrap(), facts);
    assert_eq!(
        *copy.forgets.lock().unwrap(),
        1,
        "cached descriptors let go a tick with work"
    );
    // Nothing waits any more: a later line reads its index's mode again.
    relost.add(&[line("u4/0", Some("logs"))], 0);
    relost.tick(1_000_000);
    assert_eq!(*copy.facts.lock().unwrap(), facts + 1);
}

#[test]
fn a_copy_up_that_waits_is_tried_again_after_a_growing_wait_until_kept() {
    let copy = fake(&[("logs", Some(true))]);
    copy.answers
        .lock()
        .unwrap()
        .insert("u1/0".to_owned(), vec![Err("short"), Err("short")]);
    let relost = Relost::new(Arc::clone(&copy) as Arc<dyn ShardCopy>);
    relost.add(&[line("u1/0", Some("logs"))], 0);
    relost.tick(0);
    assert_eq!(relost.stats().waiting, 1);
    // Not due before its wait.
    relost.tick(999);
    assert_eq!(copy.copies.lock().unwrap().len(), 1);
    relost.tick(1_000);
    assert_eq!(copy.copies.lock().unwrap().len(), 2);
    // The wait doubled.
    relost.tick(2_999);
    assert_eq!(copy.copies.lock().unwrap().len(), 2);
    relost.tick(3_000);
    let stats = relost.stats();
    assert_eq!((stats.waiting, stats.kept), (0, 1));
    // The index's mode was read once.
    assert_eq!(*copy.facts.lock().unwrap(), 1);
}

#[test]
fn an_unread_index_waits_and_a_gone_shard_ends() {
    let copy = fake(&[("broken", None), ("logs", Some(true))]);
    copy.answers
        .lock()
        .unwrap()
        .insert("u2/0".to_owned(), vec![Ok(Copied::Gone)]);
    let relost = Relost::new(Arc::clone(&copy) as Arc<dyn ShardCopy>);
    relost.add(
        &[line("u1/0", Some("broken")), line("u2/0", Some("logs"))],
        0,
    );
    relost.tick(0);
    let stats = relost.stats();
    assert_eq!((stats.waiting, stats.gone), (1, 1));
    assert_eq!(*copy.copies.lock().unwrap(), vec!["u2/0".to_owned()]);
}

#[test]
fn at_most_two_lines_a_tick_and_a_shard_waits_once() {
    let copy = fake(&[("logs", Some(true))]);
    let relost = Relost::new(Arc::clone(&copy) as Arc<dyn ShardCopy>);
    let lines: Vec<String> = (0..5)
        .map(|i| line(&format!("u{i}/0"), Some("logs")))
        .collect();
    relost.add(&lines, 0);
    relost.add(&lines[..2], 0);
    assert_eq!(relost.stats().waiting, 5);
    relost.tick(0);
    assert_eq!(copy.copies.lock().unwrap().len(), 2);
    assert_eq!(relost.stats().waiting, 3);
}

#[test]
fn lines_wait_in_the_file_until_their_copy_up_ends() {
    let dir = oss_testkit::TempDir::new("relost-wait");
    let file = Arc::new(RelostFile::open(dir.path()).unwrap());
    assert!(file.keep(&[
        line("u1/0", Some("logs")),
        line("u2/0", Some("logs")),
        line("u3/0", None),
    ]));
    let copy = fake(&[("logs", Some(true))]);
    copy.answers
        .lock()
        .unwrap()
        .insert("u2/0".to_owned(), vec![Err("waits")]);
    let relost = Relost::new(Arc::clone(&copy) as Arc<dyn ShardCopy>);
    relost.take_file(Arc::clone(&file), 0);
    assert_eq!(relost.stats().unnamed, 1);
    assert_eq!(
        file.lines(),
        [line("u1/0", Some("logs")), line("u2/0", Some("logs"))]
    );
    relost.tick(0);
    let again = RelostFile::open(dir.path()).unwrap();
    assert_eq!(
        again.lines(),
        [line("u2/0", Some("logs"))],
        "kept leaves the file"
    );
    assert_eq!(relost.stats().retried, 1);
    relost.tick(RETRY_FIRST_MILLIS);
    assert!(RelostFile::open(dir.path()).unwrap().lines().is_empty());
    assert!(!dir.path().join(super::super::relost_file::NAME).exists());
}

#[test]
fn the_repairs_stats_show_the_copy_ups_of_dropped_lines() {
    let stats = RepairStats {
        relost: Some(RelostStats {
            waiting: 1,
            kept: 2,
            ..RelostStats::default()
        }),
        ..RepairStats::default()
    };
    let json = stats.json();
    assert!(
        json.ends_with(
            r#","relost":{"waiting":1,"kept":2,"gone":0,"hybrid":0,"unnamed":0,"retried":0}}"#
        ),
        "{json}"
    );
}
