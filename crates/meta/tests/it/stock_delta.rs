//! docs/specs/stock-switch AC-14: a stock snapshot landed over an earlier
//! landing of the same stock shard copies only what the earlier snapshot
//! did not hold, into the container of the term taken for it, and refuses what it
//! cannot tell apart.

use oss_blob::SwapOutcome;
use oss_blob::state::StateStore;
use oss_format::{CommitManifest, ManifestEntry, encode_manifest};
use oss_meta::{Landed, RestoreError};

use crate::stock_delta_support;

#[allow(clippy::wildcard_imports)]
use stock_delta_support::*;

#[test]
fn a_delta_keeps_the_same_blobs_copies_the_rest_into_its_term_and_leaves_what_it_replaced() {
    let w = world();
    let first = Term::at(2);
    assert_eq!(
        land_as(&w, &w.first, "S1", &first, &|| true).unwrap(),
        Landed::Copied
    );
    assert_eq!(first.1.get(), 0, "a first landing takes no head");
    assert!(record(&w).contains("snapshot S1\nlanded "));
    // A kept file is never read: its chunk gone from the source, the delta
    // still lands.
    w.src.delete(&format!("{DIR}__a")).unwrap();
    assert_eq!(
        land(&w, &w.second, "S2", 5).unwrap(),
        Landed::Delta { kept: 1, copied: 2 }
    );
    let (term, files) = files_of(&w);
    assert_eq!(term, 5, "the term taken for the delta");
    let lengths: Vec<u64> = w.second.iter().map(|f| f.length).collect();
    assert_eq!(
        files,
        vec![
            ("_0.cfs".into(), "t=1".into(), lengths[0]),
            ("_1.si".into(), "t=5".into(), lengths[1]),
            ("_2.cfs".into(), "t=5".into(), lengths[2]),
        ]
    );
    assert_eq!(
        read(&*w.dst, &key_in(5, "_1.si")),
        read(&*w.src, &format!("{DIR}__b2"))
    );
    assert!(read(&*w.dst, &key_in(1, "_0.cfs")).is_some(), "kept");
    assert!(
        read(&*w.dst, &key_in(1, "_1.si")).is_some(),
        "the replaced copy is left to the collector, below the delta's term"
    );
    let (_, generation) = manifest(&w);
    assert!(record(&w).contains(&format!("snapshot S2\nlanded {generation}\n")));
    // Landed again (a retry, another member): nothing more, no head taken.
    let again = Term::at(9);
    assert_eq!(
        land_as(&w, &w.second, "S2", &again, &|| true).unwrap(),
        Landed::Already
    );
    assert_eq!(again.1.get(), 0);
    assert_eq!(manifest(&w).1, generation);
}

#[test]
fn a_landing_a_writer_published_on_takes_the_delta_and_ends_as_the_snapshot() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    // A writer that opened the landed shard publishes the same files under
    // its own name: no data changed.
    let (bytes, generation) = manifest(&w);
    let mut parsed = CommitManifest::parse(&bytes).unwrap();
    parsed.writer = Some("rust-1".into());
    let entries: Vec<ManifestEntry<'_>> = parsed
        .files()
        .iter()
        .map(|f| ManifestEntry {
            name: &f.name,
            location: f.location.encode(),
            length: f.length.unwrap(),
        })
        .collect();
    let again = encode_manifest(1, Some("rust-1"), &entries, -1, -1).unwrap();
    let key = to().manifest_key("").unwrap();
    assert!(matches!(
        state(&w).swap(&key, generation, &again).unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert!(matches!(
        land(&w, &w.second, "S2", 5).unwrap(),
        Landed::Delta { .. }
    ));
    let (_, files) = files_of(&w);
    assert_eq!(files[0].1, "t=1", "the landing's _0.cfs is kept: {files:?}");

    // A writer merged `_0.cfs` into `_9.cfs` after the landing: as a
    // restore into a closed index, the delta replaces it with snapshot 2,
    // and copies `_0.cfs` the manifest no longer holds.
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    let (bytes, generation) = manifest(&w);
    put(&*w.dst, &key_in(2, "_9.cfs"), b"merged by a writer");
    let parsed = CommitManifest::parse(&bytes).unwrap();
    let mut entries: Vec<ManifestEntry<'_>> = parsed
        .files()
        .iter()
        .filter(|f| f.name != "_0.cfs")
        .map(|f| ManifestEntry {
            name: &f.name,
            location: f.location.encode(),
            length: f.length.unwrap(),
        })
        .collect();
    entries.push(ManifestEntry {
        name: "_9.cfs",
        location: "t=2".into(),
        length: 18,
    });
    let merged = encode_manifest(2, Some("rust-1"), &entries, -1, -1).unwrap();
    assert!(matches!(
        state(&w).swap(&key, generation, &merged).unwrap(),
        SwapOutcome::Applied(_)
    ));
    assert!(matches!(
        land(&w, &w.second, "S2", 5).unwrap(),
        Landed::Delta { .. }
    ));
    let (bytes, _) = manifest(&w);
    let landed = CommitManifest::parse(&bytes).unwrap();
    let mut names: Vec<(String, String)> = landed
        .files()
        .iter()
        .map(|f| (f.name.to_string(), f.location.encode()))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("_0.cfs".to_string(), "t=5".to_string()),
            ("_1.si".to_string(), "t=5".to_string()),
            ("_2.cfs".to_string(), "t=5".to_string()),
        ]
    );
    assert!(
        read(&*w.dst, &key_in(2, "_9.cfs")).is_some(),
        "the writer's merged file is left to the collector, unnamed"
    );
    assert!(read(&*w.dst, &key_in(5, "_0.cfs")).is_some());
}

#[test]
fn a_delta_told_to_stop_changes_no_manifest_and_the_next_attempt_lands_it() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    let before = manifest(&w);
    assert!(matches!(
        land_as(&w, &w.second, "S2", &Term::at(5), &|| false),
        Err(RestoreError::Cancelled)
    ));
    assert_eq!(manifest(&w), before);
    assert!(
        record(&w).contains("snapshot S2\npending "),
        "{}",
        record(&w)
    );
    // A key the stopped attempt left in its term holds other bytes: the
    // next attempt takes a term of its own, and never names it.
    put(&*w.dst, &key_in(5, "_2.cfs"), b"left by another attempt");
    // The pending record is taken up from its base.
    assert!(matches!(
        land(&w, &w.second, "S2", 6).unwrap(),
        Landed::Delta { .. }
    ));
    assert!(record(&w).contains("snapshot S2\nlanded "));
    let (term, files) = files_of(&w);
    assert_eq!(term, 6);
    assert_eq!(
        files[2],
        ("_2.cfs".into(), "t=6".into(), w.second[2].length)
    );
}

#[test]
fn a_delta_whose_record_was_left_pending_after_its_manifest_swap_is_finished_not_redone() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    land(&w, &w.second, "S2", 5).unwrap();
    let landed = record(&w);
    let (_, generation) = manifest(&w);
    // As if the copier died between the manifest swap and the record's.
    let mut buf = vec![0u8; 1024];
    let at = state(&w).read(&record_key(), &mut buf).unwrap().unwrap();
    let pending = landed.replace(&format!("landed {generation}"), "pending 1 S1");
    let swapped = state(&w)
        .swap(&record_key(), at.generation, pending.as_bytes())
        .unwrap();
    assert!(matches!(swapped, SwapOutcome::Applied(_)));
    w.src.delete(&format!("{DIR}__c")).unwrap();
    assert_eq!(land(&w, &w.second, "S2", 5).unwrap(), Landed::Already);
    assert_eq!(manifest(&w).1, generation, "not landed again");
    assert!(record(&w).contains(&format!("landed {generation}\n")));
}

#[test]
fn a_manifest_without_a_record_takes_no_delta_and_a_first_landing_without_one_records_it() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    let mut buf = vec![0u8; 1024];
    let at = state(&w).read(&record_key(), &mut buf).unwrap().unwrap();
    assert!(state(&w).delete(&record_key(), at.generation).unwrap());
    assert!(matches!(
        land(&w, &w.second, "S2", 5),
        Err(RestoreError::NoDelta { shard: 0, .. })
    ));
    // The same snapshot's manifest, byte for byte: landed, and recorded now.
    assert_eq!(land(&w, &w.first, "S1", 2).unwrap(), Landed::Already);
    assert!(record(&w).contains("snapshot S1\nlanded "));
    assert!(matches!(
        land(&w, &w.second, "S2", 5).unwrap(),
        Landed::Delta { .. }
    ));
}

#[test]
fn a_file_under_another_repository_blob_is_copied_even_with_the_same_bytes() {
    let w = world();
    land(&w, &w.first, "S1", 2).unwrap();
    // The same bytes, length and checksum, stored by the repository as a
    // new blob: not the same file as far as the snapshot says.
    let again = stored(&*w.src, "__b3", "_1.si", b"info one");
    assert_eq!(again.checksum, w.first[1].checksum);
    let third = vec![w.first[0].clone(), again];
    listing(&*w.src, "S3", &third);
    assert!(matches!(
        land(&w, &third, "S3", 4).unwrap(),
        Landed::Delta { .. }
    ));
    let (_, files) = files_of(&w);
    assert_eq!(files[0].1, "t=1", "the same blob is kept");
    assert_eq!(files[1].1, "t=4", "another blob is copied");
}
