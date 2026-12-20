//! docs/specs/ebs-copy-confirm AC-13 to AC-15: a holder's pinned sets.

use std::collections::{BTreeMap, BTreeSet};

use oss_cluster::pins::{Applied, CommitKey, Files, MAX_AT_GENERATION, PinRefusal, ShardPins};
use proptest::prelude::*;

fn key(term: u64, generation: u64) -> CommitKey {
    CommitKey { term, generation }
}

fn set(items: &[u32]) -> BTreeSet<u32> {
    items.iter().copied().collect()
}

fn ok(pins: &mut ShardPins<u32>, k: CommitKey, files: Files, extents: &[u32]) -> Vec<u32> {
    let Applied { released, refused } = pins.apply(k, files, extents);
    assert_eq!(refused, None, "{k:?} {files:?}");
    released
}

// docs/specs/ebs-copy-confirm AC-13
#[test]
fn ac13_a_commit_stays_pinned_until_a_later_generation_proves_it_superseded() {
    let mut pins = ShardPins::new();
    assert_eq!(
        ok(&mut pins, key(1, 5), Files::Whole, &[1, 2]),
        Vec::<u32>::new()
    );
    // A merge commit names only 3: 1 and 2 stay, since it may never publish.
    assert!(ok(&mut pins, key(1, 6), Files::Whole, &[3]).is_empty());
    assert_eq!(pins.pinned(), set(&[1, 2, 3]));
    assert!(pins.keeps(key(1, 5)) && pins.keeps(key(1, 6)));
    // Another try over the same generation adds to the unproved commit.
    assert!(ok(&mut pins, key(1, 6), Files::Whole, &[4]).is_empty());
    assert_eq!(pins.pinned(), set(&[1, 2, 3, 4]));
    // Over 7: the register passed 6, so the set over 5 is superseded.
    assert_eq!(ok(&mut pins, key(1, 7), Files::Whole, &[3]), vec![1, 2]);
    assert_eq!(pins.pinned(), set(&[3, 4]));
    assert!(!pins.keeps(key(1, 5)) && pins.keeps(key(1, 6)));
}

// docs/specs/ebs-copy-confirm AC-13
#[test]
fn ac13_a_deposed_writer_that_still_publishes_keeps_its_commit_pinned() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 6), Files::Whole, &[1]);
    // A new writer asks over the same generation...
    ok(&mut pins, key(2, 6), Files::Whole, &[2]);
    // ...the old writer's swap over 6 wins, and the new one asks over 7.
    assert!(ok(&mut pins, key(2, 7), Files::Whole, &[2]).is_empty());
    assert_eq!(
        pins.pinned(),
        set(&[1, 2]),
        "the published commit over 6 stays"
    );
    assert_eq!(ok(&mut pins, key(2, 8), Files::Whole, &[5]), vec![1]);
    assert_eq!(pins.pinned(), set(&[2, 5]));
}

// docs/specs/ebs-copy-confirm AC-13
#[test]
fn ac13_writers_over_one_generation_are_capped_and_a_publish_frees_them() {
    let mut pins = ShardPins::new();
    let refused = (1..20u32).find(|&term| {
        pins.apply(key(u64::from(term), 1), Files::Whole, &[term])
            .refused
            == Some(PinRefusal::TooManyTerms)
    });
    assert_eq!(refused, Some(u32::try_from(MAX_AT_GENERATION).unwrap() + 1));
    assert_eq!(pins.sets(), MAX_AT_GENERATION);
    // A later writer over a later generation is taken, and the one after
    // lets every set over 1 go.
    ok(&mut pins, key(30, 3), Files::Whole, &[30]);
    let mut gone = ok(&mut pins, key(30, 4), Files::Whole, &[30]);
    gone.sort_unstable();
    assert_eq!(gone, vec![1, 2, 3, 4]);
    assert_eq!(pins.pinned(), set(&[30]));
}

// docs/specs/ebs-copy-confirm AC-13
#[test]
fn ac13_what_a_request_pins_again_is_not_released() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 5), Files::Whole, &[1]);
    // One part of the commit over 6 arrived; it published through others.
    ok(&mut pins, key(1, 6), Files::Whole, &[3]);
    assert_eq!(
        ok(&mut pins, key(1, 7), Files::Whole, &[1, 3, 4]),
        Vec::<u32>::new()
    );
    assert_eq!(pins.pinned(), set(&[1, 3, 4]));
}

// docs/specs/ebs-copy-confirm AC-14
#[test]
fn ac14_stale_requests_and_broken_chains_add_nothing() {
    let mut pins = ShardPins::new();
    let fresh = pins.apply(key(1, 5), Files::Over(key(1, 4)), &[1]);
    assert_eq!(
        fresh.refused,
        Some(PinRefusal::NeedWhole),
        "nothing held to add to"
    );
    ok(&mut pins, key(2, 5), Files::Whole, &[1]);
    ok(&mut pins, key(2, 6), Files::Over(key(2, 5)), &[2]);
    assert_eq!(pins.pinned(), set(&[1, 2]));
    for (k, files, why) in [
        (key(9, 4), Files::Whole, PinRefusal::Stale),
        (key(2, 7), Files::Over(key(2, 4)), PinRefusal::NeedWhole),
        (key(3, 7), Files::Over(key(1, 6)), PinRefusal::NeedWhole),
    ] {
        let before = pins.pinned();
        assert_eq!(pins.apply(k, files, &[9]).refused, Some(why), "{k:?}");
        assert!(!pins.pins(&9));
        assert!(pins.pinned().is_subset(&before));
    }
    // An increment carries its base in, at a new key or at one another list
    // started.
    ok(&mut pins, key(2, 7), Files::Whole, &[]);
    ok(&mut pins, key(2, 7), Files::Over(key(2, 6)), &[3]);
    assert_eq!(
        ok(&mut pins, key(2, 8), Files::Over(key(2, 7)), &[4]),
        Vec::<u32>::new()
    );
    assert_eq!(
        ok(&mut pins, key(2, 9), Files::Over(key(2, 8)), &[]),
        Vec::<u32>::new()
    );
    assert_eq!(pins.pinned(), set(&[1, 2, 3, 4]));
    assert_eq!(pins.set(key(2, 9)), Some(&set(&[1, 2, 3, 4])));
    assert_eq!(pins.set(key(2, 5)), None);
    assert_eq!(pins.stored(), 8, "the sets over 8 and 9, four each");
    assert_eq!(pins.clear(), set(&[1, 2, 3, 4]));
    assert!(pins.is_empty() && !pins.pins(&1));
}

/// One step of a writer history.
#[derive(Debug, Clone)]
enum Step {
    /// Writer `who` (any not fenced yet) asks over the register's
    /// generation for a commit dropping `drop` of the published files and
    /// adding `add`, in `parts` requests, each lost when its bit of `lost`
    /// is set; over its oldest usable base when `older`, else its newest.
    Ask {
        who: usize,
        drop: u8,
        add: u8,
        parts: u8,
        lost: u8,
        older: bool,
    },
    /// The `n`th pending attempt over the register's generation publishes.
    Publish(usize),
    /// A new writer takes over; the old ones keep asking until fenced.
    NewTerm,
    /// A request seen before arrives again.
    Replay(usize),
    /// The holder restarts: its pins are what a snapshot restores.
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (any::<usize>(), 0u8..3, 0u8..4, 1u8..4, any::<u8>(), any::<bool>())
            .prop_map(|(who, drop, add, parts, lost, older)| Step::Ask {
                who, drop, add, parts, lost: lost & lost.rotate_left(3), older,
            }),
        4 => any::<usize>().prop_map(Step::Publish),
        1 => Just(Step::NewTerm),
        2 => any::<usize>().prop_map(Step::Replay),
        1 => Just(Step::Restart),
    ]
}

/// A commit asked for and not yet decided: its key, its files and whether
/// the holder accepted every part.
type Attempt = (CommitKey, BTreeSet<u32>, bool);

/// A request as sent: its key, shape and extents.
type Sent = (CommitKey, Files, Vec<u32>);

/// The pins a snapshot of `pins` restores, checked to be the same.
fn snapshot(pins: &ShardPins<u32>) -> ShardPins<u32> {
    let mut restored = ShardPins::new();
    for (k, set) in pins.each() {
        restored.restore(k, set.iter().copied());
    }
    let sets = |p: &ShardPins<u32>| -> Vec<(CommitKey, BTreeSet<u32>)> {
        p.each().map(|(k, set)| (k, set.clone())).collect()
    };
    assert_eq!(sets(&restored), sets(pins), "a snapshot restores every set");
    restored
}

/// Applies one request, checking that nothing pinned goes unreleased and
/// nothing released stays pinned; the refusal, if any.
fn checked(
    pins: &mut ShardPins<u32>,
    (k, files, extents): &Sent,
) -> Result<Option<PinRefusal>, TestCaseError> {
    let before = pins.pinned();
    let Applied { released, refused } = pins.apply(*k, *files, extents);
    let after = pins.pinned();
    let released: BTreeSet<u32> = released.into_iter().collect();
    prop_assert!(
        released.is_disjoint(&after),
        "released {released:?} still pinned in {after:?}"
    );
    let mut came: BTreeSet<u32> = before.clone();
    if refused.is_none() {
        came.extend(extents.iter().copied());
    }
    // An increment also pins its base's extents, which were pinned before.
    let went: BTreeSet<u32> = after.union(&released).copied().collect();
    prop_assert_eq!(came, went, "every extent is kept or released");
    prop_assert!(
        released.is_subset(&before),
        "only what was pinned is released"
    );
    Ok(refused)
}

/// Sends one list in `parts` requests, last part first, losing those whose
/// bit of `lost` is set; whether every part arrived and was accepted, and
/// the refusals seen.
fn send(
    pins: &mut ShardPins<u32>,
    seen: &mut Vec<Sent>,
    (k, files, sent): (CommitKey, Files, &[u32]),
    parts: usize,
    lost: u8,
) -> Result<(bool, Vec<PinRefusal>), TestCaseError> {
    let size = sent.len().div_ceil(parts.max(1)).max(1);
    let mut chunks: Vec<&[u32]> = sent.chunks(size).collect();
    if chunks.is_empty() {
        chunks.push(&[]);
    }
    let mut refusals = Vec::new();
    let mut all = true;
    for (i, chunk) in chunks.into_iter().enumerate().rev() {
        let request = (k, files, chunk.to_vec());
        seen.push(request.clone());
        if lost
            .checked_shr(u32::try_from(i).unwrap_or(31))
            .unwrap_or(0)
            & 1
            == 1
        {
            all = false;
            continue;
        }
        if let Some(r) = checked(pins, &request)? {
            refusals.push(r);
        }
    }
    Ok((all && refusals.is_empty(), refusals))
}

/// A writer: its term and the lists the holder confirmed it in full, by
/// key.
type Writer = (u64, BTreeMap<CommitKey, BTreeSet<u32>>);

proptest! {
    // docs/specs/ebs-copy-confirm AC-15
    #[test]
    fn ac15_the_published_commit_a_holder_confirmed_stays_pinned(steps in prop::collection::vec(step(), 1..80)) {
        let mut pins: ShardPins<u32> = ShardPins::new();
        let (mut register_term, mut generation, mut next_file) = (1u64, 1u64, 0u32);
        let mut writers: Vec<Writer> = vec![(1, BTreeMap::new())];
        // The published commit's files, and whether the holder confirmed it.
        let mut published: (BTreeSet<u32>, bool) = (BTreeSet::new(), false);
        let mut pending: Vec<Attempt> = Vec::new();
        let mut seen: Vec<Sent> = Vec::new();
        for step in steps {
            match step {
                Step::Ask { who, drop, add, parts, lost, older } => {
                    // Writers a newer published term has not fenced yet.
                    let live: Vec<usize> = (0..writers.len()).filter(|&i| writers[i].0 >= register_term).collect();
                    let w = live[who.checked_rem(live.len()).unwrap_or(0)];
                    let current = w.saturating_add(1) == writers.len();
                    let mut files = published.0.clone();
                    let dropped: Vec<u32> = files.iter().copied().take(usize::from(drop)).collect();
                    for f in &dropped {
                        files.remove(f);
                    }
                    for _ in 0..add {
                        files.insert(next_file);
                        next_file = next_file.saturating_add(1);
                    }
                    let k = key(writers[w].0, generation);
                    let bases: Vec<(CommitKey, BTreeSet<u32>)> = writers[w]
                        .1
                        .iter()
                        .filter(|(_, had)| had.is_subset(&files))
                        .map(|(b, had)| (*b, had.clone()))
                        .collect();
                    let base = if older { bases.first() } else { bases.last() };
                    let (shape, sent): (Files, Vec<u32>) = match base {
                        Some((b, had)) => (Files::Over(*b), files.difference(had).copied().collect()),
                        None => (Files::Whole, files.iter().copied().collect()),
                    };
                    let parts = usize::from(parts);
                    let (mut done, refusals) = send(&mut pins, &mut seen, (k, shape, &sent), parts, lost)?;
                    if refusals.contains(&PinRefusal::NeedWhole) {
                        let all: Vec<u32> = files.iter().copied().collect();
                        let again = send(&mut pins, &mut seen, (k, Files::Whole, &all), parts, 0)?;
                        done = again.0;
                        prop_assert!(!again.1.contains(&PinRefusal::NeedWhole), "a whole list needs no base");
                    }
                    // A writer over the register's generation is never stale,
                    // and the newest one is refused only past the cap.
                    prop_assert!(!refusals.contains(&PinRefusal::Stale), "a request over the register's generation refused stale");
                    if current && lost == 0 && !done {
                        prop_assert!(refusals.contains(&PinRefusal::TooManyTerms));
                    }
                    if done {
                        writers[w].1.insert(k, files.clone());
                    }
                    pending.push((k, files, done));
                }
                Step::Publish(n) => {
                    let live: Vec<&Attempt> = pending
                        .iter()
                        .filter(|(k, _, _)| k.generation == generation && k.term >= register_term)
                        .collect();
                    if !live.is_empty() {
                        let (k, files, accepted) = live[n.checked_rem(live.len()).unwrap_or(0)].clone();
                        published = (files, accepted);
                        register_term = k.term;
                        generation = generation.saturating_add(1);
                        pending.retain(|(p, _, _)| p.generation >= generation);
                    }
                }
                Step::NewTerm => {
                    let term = writers.last().map_or(1, |w| w.0).saturating_add(1);
                    writers.push((term, BTreeMap::new()));
                }
                Step::Restart => {
                    pins = snapshot(&pins);
                }
                Step::Replay(i) => {
                    if !seen.is_empty() {
                        let request = seen[i.checked_rem(seen.len()).unwrap_or(0)].clone();
                        checked(&mut pins, &request)?;
                    }
                }
            }
            if published.1 {
                let pinned = pins.pinned();
                prop_assert!(published.0.is_subset(&pinned), "{:?} not within {:?}", published.0, pinned);
            }
            prop_assert!(pins.sets() <= 2 * MAX_AT_GENERATION);
        }
    }
}

// docs/specs/ebs-disk-weights AC-10
#[test]
fn a_release_drops_every_set_below_its_generation_and_keeps_the_rest() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 5), Files::Whole, &[1, 2]);
    ok(&mut pins, key(1, 6), Files::Whole, &[2, 3]);
    ok(&mut pins, key(2, 6), Files::Whole, &[4]);
    // A request over 7 keeps the newest below it: 6's sets.
    let mut asked = pins.clone();
    asked.release_below(7);
    assert!(asked.keeps(key(1, 6)) && asked.keeps(key(2, 6)));
    // A release at 7 drops them too; nothing at 7 or above is kept here.
    let mut dropped = pins.clone();
    let mut gone = dropped.drop_below(7);
    gone.sort_unstable();
    assert_eq!(gone, vec![1, 2, 3, 4]);
    assert!(dropped.is_empty());
    // At 6, the sets over 6 stay with the extents they name.
    assert_eq!(pins.drop_below(6), vec![1]);
    assert!(!pins.keeps(key(1, 5)));
    assert!(pins.keeps(key(1, 6)) && pins.keeps(key(2, 6)));
    assert_eq!(pins.pinned(), set(&[2, 3, 4]));
    // At or below the oldest kept, nothing goes.
    assert!(pins.drop_below(6).is_empty());
    assert!(pins.drop_below(0).is_empty());
    assert_eq!(pins.sets(), 2);
}

// docs/specs/metadata-on-state AC-44
#[test]
fn dropping_one_set_keeps_the_others_and_the_extents_they_name() {
    let mut pins = ShardPins::new();
    ok(&mut pins, key(1, 5), Files::Whole, &[1, 2]);
    ok(&mut pins, key(2, 6), Files::Whole, &[2, 3]);
    ok(&mut pins, key(3, 6), Files::Whole, &[2, 4]);
    // Term 2's set over 6 goes: 3 was only its; 2 is named by others.
    assert_eq!(pins.drop_set(key(2, 6)), vec![3]);
    assert!(!pins.keeps(key(2, 6)));
    assert!(pins.keeps(key(1, 5)) && pins.keeps(key(3, 6)));
    assert_eq!(pins.pinned(), set(&[1, 2, 4]));
    // A set not kept is no change.
    assert!(pins.drop_set(key(2, 6)).is_empty());
    assert!(pins.drop_set(key(9, 9)).is_empty());
    assert_eq!(pins.sets(), 2);
    // The newest generation kept is still 6: a request over 5 is stale.
    let Applied { refused, .. } = pins.apply(key(4, 5), Files::Whole, &[7]);
    assert_eq!(refused, Some(PinRefusal::Stale));
}
