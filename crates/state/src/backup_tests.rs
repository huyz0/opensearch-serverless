use std::collections::BTreeMap;

use super::*;
use crate::range::{Pending, RangeState};

fn range(start: &str, end: Option<&str>) -> RangeState {
    RangeState {
        bounded: true,
        start: start.to_owned(),
        end: end.map(str::to_owned),
        ..RangeState::default()
    }
}

fn entry(group: u64) -> Entry {
    let meta = Meta {
        index: 7,
        term: 2,
        digest: 9,
        members: Members::default(),
    };
    Entry {
        group,
        index: 7,
        term: 2,
        digest: 9,
        len: 100,
        crc: 0xdead_beef,
        key: object_key(group, &meta),
    }
}

#[test]
fn a_manifest_round_trips_and_refuses_malformed_text() {
    let m = Manifest {
        seq: 3,
        groups: vec![entry(1), entry(2), entry(1 << 62 | 5)],
    };
    assert_eq!(Manifest::decode(&m.encode()), Some(m.clone()));
    // No root, a repeated group, a key outside its group, junk.
    let no_root = Manifest {
        seq: 1,
        groups: vec![entry(2)],
    };
    assert_eq!(Manifest::decode(&no_root.encode()), None);
    let twice = Manifest {
        seq: 1,
        groups: vec![entry(1), entry(1)],
    };
    assert_eq!(Manifest::decode(&twice.encode()), None);
    let mut wrong = entry(2);
    wrong.key = wrong.key.replace("0002/", "0003/");
    let mut escape = entry(2);
    escape.key.push_str("/../../x");
    let escape = Manifest {
        seq: 1,
        groups: vec![entry(1), escape],
    };
    assert_eq!(Manifest::decode(&escape.encode()), None);
    let wrong = Manifest {
        seq: 1,
        groups: vec![entry(1), wrong],
    };
    assert_eq!(Manifest::decode(&wrong.encode()), None);
    let text = String::from_utf8(m.encode()).unwrap();
    for cut in [0, 5, text.len() - 1] {
        assert_eq!(Manifest::decode(&text.as_bytes()[..cut]), None, "{cut}");
    }
    assert_eq!(Manifest::decode(b"oss-state-backup-set 2\nseq 1\n"), None);
    assert_eq!(
        Manifest::decode(
            format!(
                "oss-state-backup-set 1\nseq 1\ngroup 1 7 2 9 1 99999999999 {}\n",
                entry(1).key
            )
            .as_bytes()
        ),
        None,
        "a crc past 32 bits"
    );
}

#[test]
fn keys_are_fixed_width_and_name_their_group() {
    let meta = Meta {
        index: 5,
        term: 3,
        digest: 0xab,
        members: Members::bootstrap(&[1]),
    };
    assert_eq!(
        object_key(2, &meta),
        "groups/0000000000000002/00000000000000000005-00000000000000000003-00000000000000ab"
    );
    assert_eq!(set_key(12), "sets/00000000000000000012");
}

#[test]
fn the_root_map_skips_tombstones_and_other_keys() {
    let mut kv = Kv::new(1 << 20);
    kv.load("ranges/", 1, &2u64.to_le_bytes());
    kv.load("ranges/m", 1, &9u64.to_le_bytes());
    kv.load("ranges/t", 1, &0u64.to_le_bytes());
    kv.load("ranges/bad", 1, b"x");
    kv.load("members/desired", 1, b"1=a");
    let map = root_map(&kv);
    assert_eq!(
        map,
        BTreeMap::from([(String::new(), 2), ("m".to_owned(), 9)])
    );
}

#[test]
fn snapshots_tile_only_when_every_mapped_group_has_its_exact_bounds() {
    let map = BTreeMap::from([(String::new(), 2), ("m".to_owned(), 9)]);
    let good = BTreeMap::from([(2, range("", Some("m"))), (9, range("m", None))]);
    assert_eq!(tiles(&map, 2, &good), Ok(Vec::new()));
    // A child cut and not yet mapped is left out, not a failure.
    let mut extra = good.clone();
    extra.insert(11, range("t", None));
    assert_eq!(tiles(&map, 2, &extra), Ok(vec![11]));
    // The parent before it shrank: it still serves the child's keys.
    let wide = BTreeMap::from([(2, range("", None)), (9, range("m", None))]);
    assert_eq!(tiles(&map, 2, &wide), Err(Gap::Bounds(2)));
    let missing = BTreeMap::from([(2, range("", Some("m")))]);
    assert_eq!(tiles(&map, 2, &missing), Err(Gap::Missing(9)));
    let mut splitting = good.clone();
    splitting.get_mut(&9).unwrap().pending = Some(Pending {
        at: "q".into(),
        child: 11,
        replicas: vec![1],
        digest: 0,
        len: 0,
    });
    assert_eq!(tiles(&map, 2, &splitting), Err(Gap::Splitting(9)));
    let unbounded = BTreeMap::from([(2, RangeState::default()), (9, range("m", None))]);
    assert_eq!(tiles(&map, 2, &unbounded), Err(Gap::Bounds(2)));
    // Before any map, only unbounded groups make a set, and the first
    // range, which serves every key, must be one of them.
    assert_eq!(tiles(&BTreeMap::new(), 2, &good), Err(Gap::Bounds(2)));
    let first = BTreeMap::from([(2, RangeState::default())]);
    assert_eq!(tiles(&BTreeMap::new(), 2, &first), Ok(Vec::new()));
    assert_eq!(
        tiles(&BTreeMap::new(), 2, &BTreeMap::new()),
        Err(Gap::Missing(2))
    );
    let other = BTreeMap::from([(2, RangeState::default()), (5, RangeState::default())]);
    assert_eq!(tiles(&BTreeMap::new(), 2, &other), Ok(vec![5]));
    assert_eq!(named(&BTreeMap::new(), 2), vec![2]);
    assert_eq!(named(&map, 2), vec![2, 9]);
}

#[test]
fn a_restored_group_keeps_every_old_id_and_removes_those_not_voting_again() {
    let mut old = Members::bootstrap(&[1, 2, 3]);
    old.ever.insert(4);
    old.removed.insert(4);
    old.learners.insert(5);
    old.ever.insert(5);
    let m = restored_members(&old, &[2, 6, 7]);
    assert!(m.check(), "{m:?}");
    assert_eq!(m.voters, [2, 6, 7].into());
    assert!(m.learners.is_empty());
    assert_eq!(m.ever, [1, 2, 3, 4, 5, 6, 7].into());
    assert_eq!(m.removed, [1, 3, 4, 5].into());
    let meta = Meta {
        index: 10,
        term: 4,
        digest: 3,
        members: old,
    };
    let r = restored_meta(&meta, &[1]).unwrap();
    assert_eq!(
        (r.index, r.term, r.digest),
        (10 + INDEX_SHIFT, 4 + INDEX_SHIFT, 3)
    );
    let far = Meta {
        index: u64::MAX,
        ..meta
    };
    assert_eq!(restored_meta(&far, &[1]), None);
}

#[test]
fn a_restored_range_takes_its_seed_index_as_epoch_and_the_root_keeps_none() {
    let mut kv = Kv::new(1 << 20);
    let mut r = range("m", None);
    r.epoch = 40;
    kv.set_range(r);
    restore_epoch(&mut kv, INDEX_SHIFT + 50);
    assert_eq!(kv.range().epoch, INDEX_SHIFT + 50);
    let mut root = Kv::new(1 << 20);
    restore_epoch(&mut root, 9);
    assert_eq!(root.range(), &RangeState::default());
}
