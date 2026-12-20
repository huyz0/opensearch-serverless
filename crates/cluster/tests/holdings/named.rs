//! docs/specs/ebs-repair-walk AC-1: record lines carry the index's name,
//! matched by the shard's name alone.

use oss_cluster::holdings::{Holdings, HoldingsError};

use super::counted::Counted;
use super::{claim, in_chunk, read};

fn lines(state: &Counted) -> Vec<(String, Option<String>)> {
    let mut found = Vec::new();
    Holdings::read_lines(state, "b/", "node-1", &mut |s, i| {
        found.push((s.to_owned(), i.map(str::to_owned)));
    })
    .unwrap();
    found.sort();
    found
}

fn named(shard: &str, index: Option<&str>) -> (String, Option<String>) {
    (shard.to_owned(), index.map(str::to_owned))
}

// docs/specs/ebs-repair-walk AC-1
#[test]
fn a_shard_is_recorded_once_with_its_index_and_matched_by_its_name() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    holdings.add("u1/0").unwrap();
    holdings.add("u1/0 logs").unwrap();
    assert_eq!(
        lines(&state),
        [named("u1/0", Some("logs"))],
        "named once learnt"
    );
    assert_eq!(read(&state), ["u1/0"], "read names shards alone");
    // A line naming no index keeps the recorded one, with no write.
    let swaps = state.calls().1;
    holdings.add("u1/0").unwrap();
    assert_eq!(state.calls().1, swaps);
    assert_eq!(lines(&state), [named("u1/0", Some("logs"))]);
    // Another name replaces it; a remove by the shard's name drops it.
    holdings.add("u1/0 other").unwrap();
    assert_eq!(lines(&state), [named("u1/0", Some("other"))]);
    holdings.apply(&["u2/1 x"], &["u1/0"]).unwrap();
    assert_eq!(lines(&state), [named("u2/1", Some("x"))]);
    // A remove given a whole line matches by its shard's name too.
    holdings.remove("u2/1 y").unwrap();
    assert!(lines(&state).is_empty());
    // One batch naming a shard and giving it bare keeps the name.
    holdings.apply(&["u4/0 logs", "u4/0"], &[]).unwrap();
    assert_eq!(lines(&state), [named("u4/0", Some("logs"))]);
    holdings.remove("u4/0").unwrap();
    for bad in ["u3/0 a b", "u3/0 ", "u 3/0"] {
        assert!(
            matches!(holdings.add(bad), Err(HoldingsError::Refused(_))),
            "{bad}"
        );
    }
}

// docs/specs/ebs-repair-walk AC-1
#[test]
fn a_reconcile_writes_names_learnt_and_keeps_names_not_known_now() {
    let state = Counted::new();
    let first = claim(&state, "e1");
    first.add("u1/0 logs").unwrap();
    first.add("u2/0").unwrap();
    first.add("u3/0 gone").unwrap();
    let mut second = claim(&state, "e2");
    // u1/0's name is not known now, u2/0's is learnt, u3/0 is not held.
    let done = second.reconcile(&["u1/0", "u2/0 metrics", "u2/0"]).unwrap();
    assert_eq!((done.added, done.removed), (0, 1));
    assert_eq!(
        lines(&state),
        [named("u1/0", Some("logs")), named("u2/0", Some("metrics"))]
    );
    // Nothing new: nothing written, and none counted.
    let swaps = state.calls().1;
    let done = second.reconcile(&["u1/0 logs", "u2/0 metrics"]).unwrap();
    assert_eq!(state.calls().1, swaps);
    assert_eq!(done.written, 0);
    // A name changed in a chunk this process wrote is written.
    second.reconcile(&["u1/0 logs", "u2/0 renamed"]).unwrap();
    assert_eq!(
        lines(&state),
        [named("u1/0", Some("logs")), named("u2/0", Some("renamed"))]
    );
}

// docs/specs/ebs-repair-walk AC-1
#[test]
fn a_name_that_does_not_fit_is_recorded_as_the_shard_alone() {
    let state = Counted::with_max(64);
    let holdings = claim(&state, "e1");
    let shard = in_chunk("u-a-longish-uuid", 3, 0);
    let index = "i".repeat(40);
    holdings.add(&format!("{shard} {index}")).unwrap();
    assert_eq!(lines(&state), [named(&shard, None)]);
    // A recorded name that no longer fits beside another shard goes too:
    // no line keeps a name the bound cut.
    let first = in_chunk("u-b", 4, 0);
    holdings.add(&format!("{first} logs")).unwrap();
    assert_eq!(lines(&state)[1..], [named(&first, Some("logs"))]);
    let second = in_chunk("u-c-longer-uuid-name", 4, 0);
    holdings.add(&format!("{second} metrics-and-more")).unwrap();
    let mut want = vec![
        named(&shard, None),
        named(&first, None),
        named(&second, None),
    ];
    want.sort();
    assert_eq!(lines(&state), want);
    // Restarted with the names known: the bound still cuts them, and a
    // reconcile counts no write it did not make.
    drop(holdings);
    let mut again = claim(&state, "e2");
    let held = [
        format!("{first} logs"),
        format!("{second} metrics-and-more"),
        shard.clone(),
    ];
    let held: Vec<&str> = held.iter().map(String::as_str).collect();
    again.reconcile(&held).unwrap();
    let done = again.reconcile(&held).unwrap();
    assert_eq!(done.written, 0);
}

// docs/specs/ebs-repair-walk AC-1
#[test]
fn clear_matches_named_lines_by_shard_name() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    holdings.add("u1/0 logs").unwrap();
    holdings.add(&in_chunk("u-other", 5, 0)).unwrap();
    drop(holdings);
    let cleared = Holdings::clear(&*state, "b/", "node-1", "e1", &|shard: &str| {
        shard == "u1/0"
    })
    .unwrap();
    assert_eq!(cleared.kept, 1, "the other shard's chunk is kept");
    assert_eq!(read(&state), [in_chunk("u-other", 5, 0)]);
}

// docs/specs/ebs-repair-walk AC-4: a retry reads and clears only the
// chunks an earlier clear kept.
#[test]
fn a_clear_names_the_chunks_it_kept_and_a_retry_reads_only_those() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let done = in_chunk("u-done", 2, 0);
    let waiting = in_chunk("u-wait", 9, 0);
    holdings.add(&format!("{done} logs")).unwrap();
    holdings.add(&format!("{waiting} logs")).unwrap();
    drop(holdings);
    let mut kept = Vec::new();
    let repaired = |s: &str| s == done;
    let cleared =
        Holdings::clear_chunks(&*state, "b/", "node-1", "e1", (&repaired, None), &mut kept)
            .unwrap();
    assert_eq!((cleared.deleted, cleared.kept), (1, 1));
    assert_eq!(kept, [9]);
    let mut found = Vec::new();
    let reads = state.calls().0;
    Holdings::read_lines_of(
        &*state,
        "b/",
        "node-1",
        kept.iter().copied(),
        &mut |s, i| {
            found.push((s.to_owned(), i.map(str::to_owned)));
        },
    )
    .unwrap();
    assert_eq!(found, [named(&waiting, Some("logs"))]);
    assert_eq!(state.calls().0, reads + 1, "one read a kept chunk");
    let mut again = Vec::new();
    let reads = state.calls().0;
    let cleared = Holdings::clear_chunks(
        &*state,
        "b/",
        "node-1",
        "e1",
        (&|_: &str| true, Some(&kept)),
        &mut again,
    )
    .unwrap();
    assert_eq!((cleared.deleted, cleared.kept), (1, 0));
    assert!(again.is_empty());
    assert_eq!(state.calls().0, reads + 2, "the owner and the one chunk");
    assert!(read(&state).is_empty());
}
