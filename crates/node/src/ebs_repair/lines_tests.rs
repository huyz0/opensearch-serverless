use std::collections::HashSet;

use oss_format::MAX_EBS_UUIDS;

use super::{EbsLines, named};

#[test]
fn counts_every_shard_and_names_every_uuid_once_or_none() {
    let mut one = EbsLines::default();
    one.wait("a/0", true);
    one.wait("a/1", true);
    let one = one.after(&EbsLines::default());
    assert!(one.lost.is_empty(), "one walk is not two in a row");
    let mut two = EbsLines::default();
    two.wait("a/0", true);
    two.wait("a/1", false);
    let two = two.after(&one);
    assert_eq!(two.lost, HashSet::from(["a/0".to_owned()]));
    let mut many = EbsLines::default();
    for i in 0..20 {
        many.wait(&format!("u{i}/0"), false);
    }
    let (lost, waiting) = named([&two, &many].into_iter());
    let lost = lost.expect("lost");
    assert_eq!((lost.count, lost.uuids), (1, vec!["a".to_owned()]));
    let waiting = waiting.expect("waiting");
    assert_eq!(waiting.count, 22);
    assert!(waiting.uuids.is_empty(), "too many to name: none named");
    let mut few = EbsLines::default();
    for i in 0..MAX_EBS_UUIDS {
        few.wait(&format!("u{i}/0"), false);
        few.wait(&format!("u{i}/1"), false);
    }
    let waiting = named([&few].into_iter()).1.expect("waiting");
    assert_eq!(waiting.count, 16);
    assert_eq!(waiting.uuids.len(), MAX_EBS_UUIDS, "each uuid named once");
    assert_eq!(named([&EbsLines::default()].into_iter()), (None, None));
}
