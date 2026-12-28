//! docs/specs/security-directory/SPEC.md, AC-1 to AC-6: a directory set that
//! moves from one marker to shards, with exact request counts.

use std::sync::Arc;

use oss_blob::S3Op::Get;
use oss_meta::{Directory, DocKind, DocSet, MetaError, SHARD_CAP, shard_of};

use crate::descriptors::doc_sets::{body, marker};
use crate::descriptors::{BASE, Backend, counted, emulator};

const KIND: DocKind = DocKind::SecurityInternalUsers;

fn dir(b: &Backend) -> Directory {
    Directory::new(Arc::clone(&b.store), BASE, KIND, 1 << 20).unwrap()
}

fn put(d: &Directory, name: &str, text: &str) {
    d.put(name, text.as_bytes(), false, &mut marker(), &mut body())
        .unwrap();
}

fn read(d: &Directory, name: &str, now: u64) -> Option<String> {
    d.get(name, now, &mut marker(), &mut body())
        .unwrap()
        .map(|b| String::from_utf8(b.to_vec()).unwrap())
}

/// Fills a set past 1000 names, so it moves.
fn moved(b: &Backend) -> Directory {
    let d = dir(b);
    for i in 0..=1000 {
        put(&d, &format!("user-{i}"), &format!("{{\"n\":{i}}}"));
    }
    d
}

#[test]
fn a_set_below_the_cap_stays_flat_and_the_1001st_name_moves_it() {
    let b = emulator();
    let d = dir(&b);
    for i in 0..1000 {
        put(&d, &format!("user-{i}"), "{}");
    }
    assert!(!d.is_moved());
    assert_eq!(d.flat().names(&mut marker()).unwrap().len(), 1000);
    put(&d, "user-1000", "{\"n\":1000}");
    assert!(d.is_moved());
    assert!(matches!(
        d.flat().names(&mut marker()),
        Err(MetaError::Moved)
    ));
    // Every name, old and new, reads from the shards.
    d.refresh(&mut marker()).unwrap();
    assert_eq!(read(&d, "user-0", 0).as_deref(), Some("{}"));
    assert_eq!(read(&d, "user-1000", 0).as_deref(), Some("{\"n\":1000}"));
    assert_eq!(read(&d, "nobody", 0), None);
}

#[test]
fn another_node_finds_a_moved_set_through_the_flat_marker() {
    let b = emulator();
    let a = moved(&b);
    let other = dir(&b);
    assert!(!other.is_moved());
    assert!(matches!(
        other.flat().names(&mut marker()),
        Err(MetaError::Moved)
    ));
    other.note_moved();
    other.refresh(&mut marker()).unwrap();
    assert_eq!(read(&other, "user-500", 0).as_deref(), Some("{\"n\":500}"));
    drop(a);
}

#[test]
fn a_lookup_costs_two_requests_cold_one_for_a_missing_name_and_none_warm() {
    let b = emulator();
    let d = moved(&b);
    let reader = dir(&b);
    reader.note_moved();
    let (_, sent) = counted(b.meter(), || reader.refresh(&mut marker()).unwrap());
    assert_eq!(sent, [(Get, 1)], "the root alone");
    let (found, sent) = counted(b.meter(), || read(&reader, "user-7", 10));
    assert_eq!(
        (found.as_deref(), sent),
        (Some("{\"n\":7}"), vec![(Get, 2)])
    );
    let (_, sent) = counted(b.meter(), || read(&reader, "user-7", 11));
    assert_eq!(sent, [], "warm");
    let (none, sent) = counted(b.meter(), || read(&reader, "nobody-here", 12));
    assert_eq!((none, sent), (None, vec![(Get, 1)]));
    let (_, sent) = counted(b.meter(), || read(&reader, "nobody-here", 13));
    assert_eq!(sent, [], "an absent name is remembered too");
    drop(d);
}

#[test]
fn a_change_drops_only_the_changed_shard_from_another_nodes_cache() {
    let b = emulator();
    let writer = moved(&b);
    let node = dir(&b);
    node.note_moved();
    node.refresh(&mut marker()).unwrap();
    // A name in another shard than user-1, so the change cannot touch it.
    let other = (2..)
        .map(|i| format!("user-{i}"))
        .find(|n| shard_of(n) != shard_of("user-1"))
        .unwrap();
    assert!(read(&node, "user-1", 1).is_some() && read(&node, &other, 1).is_some());
    put(&writer, "user-1", "{\"n\":-1}");
    let (_, sent) = counted(b.meter(), || node.refresh(&mut marker()).unwrap());
    assert_eq!(sent, [(Get, 1)], "one root GET, nothing else");
    let (kept, sent) = counted(b.meter(), || read(&node, &other, 2));
    assert!(kept.is_some());
    assert_eq!(sent, [], "an unchanged shard stays cached");
    let (changed, sent) = counted(b.meter(), || read(&node, "user-1", 2));
    assert_eq!(changed.as_deref(), Some("{\"n\":-1}"));
    assert_eq!(sent, [(Get, 2)]);
}

#[test]
fn a_node_too_far_behind_drops_everything() {
    let b = emulator();
    let writer = moved(&b);
    let node = dir(&b);
    node.note_moved();
    node.refresh(&mut marker()).unwrap();
    assert!(read(&node, "user-3", 1).is_some());
    for i in 0..200 {
        put(&writer, "user-9", &format!("{{\"v\":{i}}}"));
    }
    node.refresh(&mut marker()).unwrap();
    let (_, sent) = counted(b.meter(), || read(&node, "user-3", 2));
    assert_eq!(sent, [(Get, 2)], "the log did not reach back, so all went");
}

#[test]
fn a_delete_of_an_absent_name_still_moves_the_root() {
    let b = emulator();
    let writer = moved(&b);
    let node = dir(&b);
    node.note_moved();
    let before = node.refresh(&mut marker()).unwrap();
    assert!(!writer.delete("never-was", &mut marker()).unwrap());
    assert!(node.refresh(&mut marker()).unwrap() > before);
    assert!(writer.delete("user-5", &mut marker()).unwrap());
    node.refresh(&mut marker()).unwrap();
    assert_eq!(read(&node, "user-5", 1), None);
}

#[test]
fn a_writer_that_died_before_the_root_is_caught_by_the_max_age() {
    let b = emulator();
    let writer = moved(&b);
    let node = Directory::new(Arc::clone(&b.store), BASE, KIND, 1 << 20)
        .unwrap()
        .with_max_age(1000);
    node.note_moved();
    node.refresh(&mut marker()).unwrap();
    assert_eq!(read(&node, "user-4", 0).as_deref(), Some("{\"n\":4}"));
    // The shard changes, the root does not: a writer died between the two.
    let shard = DocSet::new(
        Arc::clone(&b.store),
        &oss_meta::shard_base(BASE, KIND, shard_of("user-4")).unwrap(),
        KIND,
    )
    .unwrap();
    shard
        .put("user-4", b"{\"n\":\"new\"}", false, &mut marker())
        .unwrap();
    node.refresh(&mut marker()).unwrap();
    assert_eq!(read(&node, "user-4", 999).as_deref(), Some("{\"n\":4}"));
    assert_eq!(
        read(&node, "user-4", 1000).as_deref(),
        Some("{\"n\":\"new\"}")
    );
    // A branch gateway invalidates on admission. A recovered deletion
    // must be visible even at the same instant and root version.
    let version = node.refresh(&mut marker()).unwrap();
    assert!(shard.delete("user-4", &mut marker()).unwrap());
    assert!(read(&node, "user-4", 1000).is_some());
    node.invalidate();
    assert_eq!(node.refresh(&mut marker()).unwrap(), version);
    assert_eq!(read(&node, "user-4", 1000), None);
    drop(writer);
}

#[test]
fn a_full_shard_refuses_a_new_name_and_still_takes_a_replace() {
    let b = emulator();
    let d = moved(&b);
    let target = shard_of("seed");
    let names: Vec<String> = (0u64..)
        .map(|i| format!("n{i}"))
        .filter(|n| shard_of(n) == target)
        .take(SHARD_CAP + 1)
        .collect();
    for n in &names[..SHARD_CAP] {
        put(&d, n, "{}");
    }
    let refused = d.put(&names[SHARD_CAP], b"{}", false, &mut marker(), &mut body());
    assert!(
        matches!(refused, Err(MetaError::TooManyDocs)),
        "{refused:?}"
    );
    put(&d, &names[0], "{\"again\":1}");
}

#[test]
fn pages_cover_every_name_once_by_whole_shards() {
    let b = emulator();
    let d = moved(&b);
    let mut seen = Vec::new();
    let mut from = 0;
    loop {
        let next = d
            .page(from, 300, &mut marker(), &mut body(), &mut |n, _| {
                seen.push(n.to_owned());
            })
            .unwrap();
        match next {
            Some(n) => from = n,
            None => break,
        }
    }
    let mut all = seen.clone();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 1001);
    assert_eq!(seen.len(), 1001, "no name twice");
}

/// A security register a branch migration moved into the journal reads as
/// no marker at all, so a node still on the backing copy fails loudly.
#[test]
fn a_register_moved_into_the_branch_journal_is_no_marker() {
    let moved = oss_blob::branch::live::MOVED;
    assert!(oss_format::DocSetMarker::parse(moved).is_err());
    assert!(oss_format::Root::parse(moved).is_err());
}
