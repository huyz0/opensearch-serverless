//! Extents: planning runs and the index of held runs (`#[cfg(test)]` only).

use super::*;

// docs/specs/ebs-scrub AC-9
#[test]
fn a_walk_over_the_index_resumes_after_any_extent_in_key_then_offset_order() {
    let extents = Extents::new(16);
    for (key, offset, len) in [
        ("b", 0, 9),
        ("a", 10, 5),
        ("a", 0, 20),
        ("a", 0, 4),
        ("c", 3, 3),
    ] {
        extents.hold(key, offset, len).unwrap();
    }
    let mut walked = Vec::new();
    let mut at: Option<(String, u64, u64)> = None;
    while let Some(next) = extents.next_after(at.as_ref().map(|(k, o, l)| (k.as_str(), *o, *l))) {
        walked.push(next.clone());
        at = Some(next);
    }
    let owned = |k: &str, o, l| (k.to_owned(), o, l);
    assert_eq!(
        walked,
        [
            owned("a", 0, 4),
            owned("a", 0, 20),
            owned("a", 10, 5),
            owned("b", 0, 9),
            owned("c", 3, 3)
        ]
    );
    // A cursor whose own extent went meanwhile resumes at the next one.
    extents.release("a", 0, 20);
    assert_eq!(
        extents.next_after(Some(("a", 0, 20))),
        Some(owned("a", 10, 5))
    );
    extents.hold("a", 0, 20).unwrap();
    // As does one after an extent released meanwhile.
    extents.release("a", 10, 5);
    assert_eq!(
        extents.next_after(Some(("a", 0, 20))),
        Some(owned("b", 0, 9))
    );
    assert_eq!(
        extents.next_after(Some(("aa", 0, 0))),
        Some(owned("b", 0, 9))
    );
    assert_eq!(extents.next_after(Some(("c", 3, 3))), None);
}

#[test]
fn a_local_key_names_the_run() {
    assert_eq!(local_key("packs/n/e=1/2", 17, 300), "packs/n/e=1/2#17:300");
}

#[test]
fn touching_and_overlapping_ranges_merge_and_gaps_and_keys_do_not() {
    let files = [
        ("p", 100, 50),
        ("p", 0, 40),
        ("p", 40, 20),  // touches the first: 0..60
        ("p", 150, 10), // touches 100..150: 100..160
        ("p", 120, 5),  // inside 100..160
        ("s", 0, 0),    // empty: dropped
        ("s", 0, 9),
        ("q", 60, 1), // another key, same offsets
    ];
    let extents = plan(&mut files.into_iter());
    let got: Vec<_> = extents.iter().map(|b| (b.key, b.offset, b.len)).collect();
    assert_eq!(
        got,
        [("p", 0, 60), ("p", 100, 60), ("q", 60, 1), ("s", 0, 9)]
    );
}

// docs/specs/ebs-extent-checksums AC-5
#[test]
fn runs_join_touching_files_only_and_keep_each_files_length() {
    let files = [
        ("p", 100, 50),
        ("p", 0, 40),
        ("p", 40, 20),  // touches the first: 0..60
        ("p", 40, 20),  // listed twice: once
        ("p", 150, 10), // touches 100..150: 100..160
        ("p", 120, 5),  // inside 100..150 but no file: apart
        ("s", 0, 0),    // empty: dropped
        ("s", 0, 9),
    ];
    let runs = plan_runs(&mut files.into_iter());
    let got: Vec<_> = runs
        .iter()
        .map(|r| (r.key, r.offset, r.len, r.files.clone()))
        .collect();
    assert_eq!(
        got,
        [
            ("p", 0, 60, vec![40, 20]),
            ("p", 100, 60, vec![50, 10]),
            ("p", 120, 5, vec![5]),
            ("s", 0, 9, vec![9]),
        ]
    );
    let blob = runs[0].blob();
    assert_eq!((blob.offset, blob.len, blob.files), (0, 60, &[40, 20][..]));
}

#[test]
fn a_held_extent_covers_ranges_inside_it_only() {
    let extents = Extents::new(4);
    extents.hold("k", 100, 50).unwrap();
    extents.hold("k", 0, 10).unwrap();
    extents.hold("k", 0, 10).unwrap();
    assert_eq!(extents.len(), 2);
    assert_eq!(extents.covering("k", 100, 50), Some((100, 50)));
    assert_eq!(extents.covering("k", 120, 30), Some((100, 50)));
    assert_eq!(extents.covering("k", 140, 0), Some((100, 50)));
    assert_eq!(extents.covering("k", 140, 11), None, "crosses the end");
    assert_eq!(extents.covering("k", 90, 20), None, "starts before");
    assert_eq!(extents.covering("k", 150, 0), None, "a point past the end");
    assert_eq!(extents.covering("k", 5, 5), Some((0, 10)));
    assert_eq!(extents.covering("other", 0, 1), None);
    // Of two runs holding a start, the one running furthest answers.
    extents.hold("k", 100, 80).unwrap();
    assert_eq!(extents.covering("k", 120, 0), Some((100, 80)));
    assert_eq!(extents.covering("k", 160, 15), Some((100, 80)));
}

#[test]
fn empty_and_overflowing_extents_are_not_held_and_release_frees_one() {
    let extents = Extents::new(4);
    extents.hold("k", 5, 0).unwrap();
    assert!(extents.is_empty());
    assert!(matches!(
        extents.hold("k", u64::MAX, 2),
        Err(BlobError::InvalidArgument(_))
    ));
    extents.hold("k", 0, 10).unwrap();
    extents.hold("k", 20, 10).unwrap();
    extents.release("k", 0, 10);
    extents.release("k", 0, 10);
    extents.release("none", 0, 1);
    assert_eq!(extents.len(), 1);
    assert_eq!(extents.covering("k", 0, 1), None);
    extents.release("k", 20, 10);
    assert!(extents.is_empty());
}

#[test]
fn the_bound_refuses_and_dropping_frees() {
    let extents = Extents::new(2);
    extents.hold("a", 0, 1).unwrap();
    extents.hold("b", 0, 1).unwrap();
    assert_eq!(extents.hold("c", 0, 1), Err(BlobError::CapacityExceeded));
    assert!(!extents.room_for(0));
    assert_eq!(extents.drop_key("a"), [(0, 1)]);
    assert!(extents.drop_key("a").is_empty());
    extents.hold("c", 0, 1).unwrap();
    let mut gone = Vec::new();
    extents.retain(&|key, _, _| key == "c", &mut |key, o, l| {
        gone.push((key.to_owned(), o, l))
    });
    assert_eq!(gone, [("b".to_owned(), 0, 1)]);
    assert_eq!(extents.len(), 1);
    assert!(!extents.is_empty());
    extents.retain(&|_, _, _| false, &mut |_, _, _| {});
    assert!(extents.is_empty());
}

#[test]
fn the_byte_bound_refuses_and_every_way_of_forgetting_frees_bytes() {
    let extents = Extents::new(10).with_max_bytes(100);
    extents.hold("a", 0, 60).unwrap();
    assert!(extents.room_for(40) && !extents.room_for(41));
    assert_eq!((extents.max_bytes(), extents.max_len()), (100, 10));
    assert_eq!(extents.runs_of("a"), [(0, 60)]);
    assert!(extents.runs_of("none").is_empty());
    assert_eq!(extents.hold("b", 0, 41), Err(BlobError::CapacityExceeded));
    extents.hold("b", 0, 40).unwrap();
    extents.hold("b", 0, 40).unwrap();
    assert_eq!(extents.bytes(), 100);
    extents.release("b", 0, 40);
    extents.release("b", 0, 40);
    assert_eq!(extents.bytes(), 60);
    extents.hold("c", 5, 30).unwrap();
    extents.drop_key("a");
    assert_eq!(extents.bytes(), 30);
    extents.retain(&|_, _, _| false, &mut |_, _, _| {});
    assert_eq!((extents.bytes(), extents.len()), (0, 0));
}
