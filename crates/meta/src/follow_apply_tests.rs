//! One step of following a leader shard from another store; compiled only
//! under `#[cfg(test)]` from the parent module.

use oss_blob::{BlobError, BlobResult, ByteRange, Emulator, PriceClass, S3Op, SliceSource};
use oss_format::{FileLocation, encode_manifest_with_docs};

use super::*;

const LEADER_BASE: &str = "leader/";
const BASE: &str = "follower/";
const LEADER: ShardAt<'static> = ("logs", "Lu1", 0);
const FOLLOWER: ShardAt<'static> = ("logs-copy", "Fu1", 0);

/// `body` as a Lucene file: the bytes, then a footer whose CRC covers all
/// but its last eight bytes.
fn lucene(body: &[u8]) -> Vec<u8> {
    let mut file = body.to_vec();
    file.extend_from_slice(&[0xC0, 0x28, 0x93, 0xE8, 0, 0, 0, 0]);
    let crc = crc32fast::hash(&file);
    file.extend_from_slice(&u64::from(crc).to_be_bytes());
    file
}

fn at(shard: ShardAt<'static>) -> ShardRef<'static> {
    ShardRef {
        index: shard.0,
        uuid: shard.1,
        shard: shard.2,
    }
}

fn put(store: &Emulator, key: &str, bytes: &[u8]) {
    store
        .put(key, &mut SliceSource::new(bytes), &mut vec![0u8; 1 << 16])
        .unwrap();
}

fn get(store: &Emulator, key: &str) -> Option<Vec<u8>> {
    let mut got = Vec::new();
    let mut sink = |chunk: &[u8]| -> BlobResult<()> {
        got.extend_from_slice(chunk);
        Ok(())
    };
    match store.get(key, ByteRange::Full, &mut vec![0u8; 1 << 16], &mut sink) {
        Ok(_) => Some(got),
        Err(_) => None,
    }
}

/// A leader publishing at `term`: each `(name, body)` whole in `t=<term>`,
/// except `_0.si`, which lies in a node pack after eight other bytes, as a
/// member publishes small files.
fn publish(leader: &Emulator, term: u64, files: &[(&str, &[u8])]) {
    let shard = at(LEADER);
    let term_dir = format!("t={term}");
    let mut entries = Vec::new();
    for (name, body) in files {
        let bytes = lucene(body);
        let length = u64::try_from(bytes.len()).unwrap();
        let location = if *name == "_0.si" {
            let packed = FileLocation::NodePacked {
                node: "rust-1",
                epoch: 2,
                ordinal: 5,
                offset: 8,
                length,
            };
            let (key, _) = shard.blob_key(LEADER_BASE, name, &packed).unwrap();
            let mut pack = b"another!".to_vec();
            pack.extend_from_slice(&bytes);
            put(leader, &key, &pack);
            packed.encode()
        } else {
            let whole = FileLocation::Whole {
                term_dir: &term_dir,
            };
            let (key, _) = shard.blob_key(LEADER_BASE, name, &whole).unwrap();
            put(leader, &key, &bytes);
            whole.encode()
        };
        entries.push((name.to_string(), location, length));
    }
    let entries: Vec<ManifestEntry<'_>> = entries
        .iter()
        .map(|(name, location, length)| ManifestEntry {
            name,
            location: location.clone(),
            length: *length,
        })
        .collect();
    let value =
        encode_manifest_with_docs(term, Some("rust-1"), &entries, 7, 2, None, Some(5)).unwrap();
    let key = shard.manifest_key(LEADER_BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    match leader.read_register(&key, &mut buf).unwrap() {
        Some(read) => {
            leader.swap_register(&key, read.generation, &value).unwrap();
        }
        None => {
            leader.create_register(&key, &value).unwrap();
        }
    }
}

fn stores() -> (Arc<Emulator>, Arc<Emulator>) {
    (
        Arc::new(Emulator::new(1 << 22, 1)),
        Arc::new(Emulator::new(1 << 22, 1)),
    )
}

fn copier(leader: &Arc<Emulator>, follower: &Arc<Emulator>) -> FollowCopy {
    FollowCopy::new(
        Arc::clone(leader) as Arc<dyn BlobStore>,
        LEADER_BASE,
        Arc::clone(follower) as Arc<dyn BlobStore>,
        BASE,
    )
}

fn step(copy: &FollowCopy) -> Result<Followed, RestoreError> {
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    copy.follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        &|| true,
    )
}

/// Each file of a manifest: its name, location and length.
type Named = Vec<(String, String, u64)>;

/// The follower's manifest: its term and each file's location and length.
fn manifest(follower: &Emulator) -> Option<(u64, Named)> {
    let key = at(FOLLOWER).manifest_key(BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = follower.read_register(&key, &mut buf).unwrap()?;
    let commit = CommitManifest::parse(&buf[..read.len]).unwrap();
    let mut files: Vec<_> = commit
        .files()
        .iter()
        .map(|f| (f.name.to_string(), f.location.encode(), f.length.unwrap()))
        .collect();
    files.sort();
    Some((commit.term, files))
}

/// The bytes the follower's manifest names for `name`.
fn follower_file(follower: &Emulator, name: &str) -> Vec<u8> {
    let (_, files) = manifest(follower).unwrap();
    let (_, location, _) = files.iter().find(|(n, _, _)| n == name).unwrap();
    let (key, _) = at(FOLLOWER)
        .blob_key(BASE, name, &FileLocation::parse(location).unwrap())
        .unwrap();
    get(follower, &key).unwrap()
}

fn landed_names(followed: &Followed) -> Vec<String> {
    match followed {
        Followed::Landed { names, .. } => names.clone(),
        other => panic!("not landed: {other:?}"),
    }
}

#[test]
fn a_first_step_copies_every_leader_file_above_the_follower_term_and_lands_its_manifest() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    let done = step(&copier(&leader, &follower)).unwrap();
    assert_eq!(landed_names(&done), ["_0.cfs", "_0.si"]);
    let (term, files) = manifest(&follower).unwrap();
    assert_eq!(term, 1, "one past no manifest");
    for (name, location, _) in &files {
        assert_eq!(location, "t=1", "{name} copied whole into t=1");
    }
    assert_eq!(follower_file(&follower, "_0.cfs"), lucene(b"compound"));
    assert_eq!(follower_file(&follower, "_0.si"), lucene(b"info"));
}

#[test]
fn a_step_with_the_same_files_reads_two_registers_and_writes_nothing() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = copier(&leader, &follower);
    step(&copy).unwrap();
    let before: Vec<u64> = S3Op::ALL
        .iter()
        .map(|op| follower.meter().count(*op) + leader.meter().count(*op))
        .collect();
    assert_eq!(step(&copy).unwrap(), Followed::Unchanged { term: 1 });
    let spent: Vec<(S3Op, u64)> = S3Op::ALL
        .iter()
        .zip(&before)
        .map(|(op, b)| {
            (
                *op,
                follower.meter().count(*op) + leader.meter().count(*op) - b,
            )
        })
        .filter(|(_, n)| *n > 0)
        .collect();
    let reads: u64 = spent.iter().map(|(_, n)| n).sum();
    assert_eq!(reads, 2, "{spent:?}");
    for (op, _) in &spent {
        assert_eq!(op.price_class(), PriceClass::GetClass, "{spent:?}");
    }
}

#[test]
fn a_later_commit_keeps_held_files_where_they_are_and_copies_the_new_into_the_next_term() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    let copy = copier(&leader, &follower);
    step(&copy).unwrap();
    // A merge: `_0.si` dropped, `_1.cfs` added.
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    match step(&copy).unwrap() {
        Followed::Landed { term, files, .. } => {
            assert_eq!((term, files), (2, 1), "only the new file copied, at term 2");
        }
        other => panic!("{other:?}"),
    }
    let (term, files) = manifest(&follower).unwrap();
    assert_eq!(term, 2);
    let locations: Vec<(&str, &str)> = files
        .iter()
        .map(|(n, l, _)| (n.as_str(), l.as_str()))
        .collect();
    assert_eq!(locations, [("_0.cfs", "t=1"), ("_1.cfs", "t=2")]);
    assert_eq!(follower_file(&follower, "_1.cfs"), lucene(b"merged"));
}

#[test]
fn the_leader_store_is_never_written() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    let puts = leader.meter().class_total(PriceClass::PutClass);
    step(&copier(&leader, &follower)).unwrap();
    assert_eq!(leader.meter().class_total(PriceClass::PutClass), puts);
}

#[test]
fn a_step_after_another_follower_landed_finds_the_work_done() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (first, second) = (copier(&leader, &follower), copier(&leader, &follower));
    step(&first).unwrap();
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    step(&first).unwrap();
    assert_eq!(step(&second).unwrap(), Followed::Unchanged { term: 2 });
    assert_eq!(follower_file(&follower, "_1.cfs"), lucene(b"merged"));
}

#[test]
fn a_step_whose_swap_loses_is_a_conflict_and_leaves_the_winner() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = copier(&leader, &follower);
    step(&copy).unwrap();
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    // Another follower lands term 2 while this one copies.
    let racer = copier(&leader, &follower);
    let cancel = || {
        step(&racer).unwrap();
        false
    };
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let lost = copy.follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &cancel,
        &|| true,
    );
    assert!(
        matches!(lost, Err(RestoreError::Conflict { shard: 0 })),
        "{lost:?}"
    );
    let (term, _) = manifest(&follower).unwrap();
    assert_eq!(term, 2, "the winner's manifest stands");
    assert_eq!(follower_file(&follower, "_1.cfs"), lucene(b"merged"));
}

#[test]
fn a_leader_file_retired_mid_follow_fails_the_step_and_keeps_the_follower_commit() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = copier(&leader, &follower);
    step(&copy).unwrap();
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    let (key, _) = at(LEADER)
        .blob_key(
            LEADER_BASE,
            "_1.cfs",
            &FileLocation::Whole { term_dir: "t=4" },
        )
        .unwrap();
    leader.delete(&key).unwrap();
    let failed = step(&copy);
    assert!(
        matches!(failed, Err(RestoreError::Blob(BlobError::NotFound))),
        "{failed:?}"
    );
    let (term, files) = manifest(&follower).unwrap();
    assert_eq!(
        (term, files.len()),
        (1, 1),
        "the follower commit is untouched"
    );
}

#[test]
fn a_leader_that_never_published_has_nothing_to_follow() {
    let (leader, follower) = stores();
    assert_eq!(
        step(&copier(&leader, &follower)).unwrap(),
        Followed::NoCommit
    );
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_cancel_before_a_copy_stops_the_step_with_no_manifest() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let cancelled = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| true,
        &|| true,
    );
    assert!(matches!(cancelled, Err(RestoreError::Cancelled)));
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_step_its_follow_no_longer_allows_lands_nothing_after_the_copy() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    step(&copier(&leader, &follower)).unwrap();
    let before = follower_commit(&follower);
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let asked = std::cell::Cell::new(0);
    let refused = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        &|| {
            asked.set(asked.get() + 1);
            false
        },
    );
    assert!(matches!(refused, Err(RestoreError::Cancelled)), "{refused:?}");
    assert_eq!(asked.get(), 1, "asked once, before the swap");
    assert_eq!(follower_commit(&follower), before, "the manifest is unmoved");
}

#[test]
fn a_first_manifest_its_follow_ended_during_the_create_is_taken_back() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let asked = std::cell::Cell::new(0);
    let refused = copier(&leader, &follower).follow_shard(
        LEADER,
        FOLLOWER,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        // Allowed before the create, ended by the time it is asked again.
        &|| {
            asked.set(asked.get() + 1);
            asked.get() == 1
        },
    );
    assert!(matches!(refused, Err(RestoreError::Cancelled)), "{refused:?}");
    assert_eq!(asked.get(), 2, "asked before the create and after it");
    assert!(manifest(&follower).is_none(), "the create is taken back");
    assert!(
        step(&copier(&leader, &follower)).is_ok(),
        "a later follow creates it again"
    );
}

/// The follower manifest's register value, parsed.
fn follower_commit(follower: &Emulator) -> Vec<u8> {
    let key = at(FOLLOWER).manifest_key(BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = follower.read_register(&key, &mut buf).unwrap().unwrap();
    buf[..read.len].to_vec()
}

#[test]
fn the_landed_manifest_carries_the_leaders_docs_and_names_no_writer_or_log_position() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    step(&copier(&leader, &follower)).unwrap();
    let value = follower_commit(&follower);
    let commit = CommitManifest::parse(&value).unwrap();
    assert_eq!(commit.docs, 5);
    assert!(commit.writer.is_none());
    assert_eq!((commit.wal_ordinal, commit.stage_sequence), (-1, -1));
    assert!(commit.holders.is_empty());
}

#[test]
fn a_leader_file_failing_its_footer_check_lands_no_manifest() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (key, _) = at(LEADER)
        .blob_key(
            LEADER_BASE,
            "_0.cfs",
            &FileLocation::Whole { term_dir: "t=3" },
        )
        .unwrap();
    let mut torn = lucene(b"compound");
    torn[0] ^= 0xFF;
    put(&leader, &key, &torn);
    assert!(step(&copier(&leader, &follower)).is_err());
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_file_of_the_same_name_at_another_length_is_copied_again() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = copier(&leader, &follower);
    step(&copy).unwrap();
    publish(&leader, 4, &[("_0.cfs", b"a longer compound")]);
    step(&copy).unwrap();
    let (_, files) = manifest(&follower).unwrap();
    assert_eq!(files[0].1, "t=2");
    assert_eq!(
        follower_file(&follower, "_0.cfs"),
        lucene(b"a longer compound")
    );
}

#[test]
fn a_taken_follower_key_at_another_length_is_refused_not_named() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let (dest, _) = at(FOLLOWER)
        .blob_key(BASE, "_0.cfs", &FileLocation::Whole { term_dir: "t=1" })
        .unwrap();
    put(&follower, &dest, b"some other file");
    let refused = step(&copier(&leader, &follower));
    assert!(
        matches!(refused, Err(RestoreError::Unsupported(_))),
        "{refused:?}"
    );
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_commit_a_follower_writer_published_keeps_none_of_its_files() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    // A writer's commit on the follower naming a file of the same name and
    // length at its own term.
    let mine = lucene(b"compound");
    let (key, _) = at(FOLLOWER)
        .blob_key(BASE, "_0.cfs", &FileLocation::Whole { term_dir: "t=1" })
        .unwrap();
    put(&follower, &key, &mine);
    let entries = [ManifestEntry {
        name: "_0.cfs",
        location: "t=1".into(),
        length: u64::try_from(mine.len()).unwrap(),
    }];
    let value = encode_manifest_with_docs(1, Some("n1"), &entries, -1, -1, None, None).unwrap();
    follower
        .create_register(&at(FOLLOWER).manifest_key(BASE).unwrap(), &value)
        .unwrap();
    match step(&copier(&leader, &follower)).unwrap() {
        Followed::Landed { term, files, .. } => assert_eq!((term, files), (2, 1)),
        other => panic!("{other:?}"),
    }
    let (_, files) = manifest(&follower).unwrap();
    assert_eq!(files[0].1, "t=2", "copied, not kept");
}

#[test]
fn a_leader_file_only_node_disks_hold_is_unsupported() {
    let (leader, follower) = stores();
    let entries = [ManifestEntry {
        name: "_0.cfs",
        location: FileLocation::OnDisks {
            term_dir: "t=3",
            blob: "x",
            offset: 0,
            length: 9,
        }
        .encode(),
        length: 9,
    }];
    let value = encode_manifest_with_docs(3, None, &entries, -1, -1, None, None).unwrap();
    leader
        .create_register(&at(LEADER).manifest_key(LEADER_BASE).unwrap(), &value)
        .unwrap();
    let refused = step(&copier(&leader, &follower));
    assert!(
        matches!(refused, Err(RestoreError::Unsupported(_))),
        "{refused:?}"
    );
}
