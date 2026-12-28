//! `MetadataSnapshot.recoveryDiff` and its helpers, after
//! `StoreTests.testRecoveryDiff` (3.10.0): a group (a segment's files, or
//! the commit's `segments_N` and `.liv` files) is identical only when all
//! of it is.

use super::*;

fn md(name: &str, length: i64, checksum: &str) -> StoreFileMetadata {
    StoreFileMetadata {
        name: name.to_owned(),
        length,
        checksum: checksum.to_owned(),
        written_by: "10.6.0".to_owned(),
        hash: Vec::new(),
    }
}

fn snapshot(files: &[StoreFileMetadata]) -> MetadataSnapshot {
    MetadataSnapshot {
        files: files.to_vec(),
        commit_user_data: Vec::new(),
        num_docs: 0,
    }
}

fn names(files: &[StoreFileMetadata]) -> Vec<&str> {
    let mut out: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    out.sort_unstable();
    out
}

fn source() -> Vec<StoreFileMetadata> {
    vec![
        md("_0.si", 300, "a"),
        md("_0.cfs", 3000, "b"),
        md("_0.cfe", 500, "c"),
        md("_1.si", 300, "d"),
        md("_1.fdt", 900, "e"),
        md("_1_2.liv", 40, "f"),
        md("segments_5", 400, "g"),
    ]
}

#[test]
fn test_recovery_diff_of_the_same_commit_is_all_identical() {
    let s = snapshot(&source());
    let diff = recovery_diff(&s, &s);
    assert_eq!(diff.identical.len(), 7);
    assert!(diff.different.is_empty() && diff.missing.is_empty());
}

#[test]
fn test_recovery_diff_sends_a_whole_segment_when_one_file_differs() {
    let mut target = source();
    target[1] = md("_0.cfs", 3000, "other");
    let diff = recovery_diff(&snapshot(&source()), &snapshot(&target));
    assert_eq!(names(&diff.different), ["_0.cfe", "_0.cfs", "_0.si"]);
    assert_eq!(
        names(&diff.identical),
        ["_1.fdt", "_1.si", "_1_2.liv", "segments_5"]
    );
    assert!(diff.missing.is_empty());
}

#[test]
fn test_recovery_diff_sends_the_commit_group_when_only_deletes_differ() {
    let mut target = source();
    target[5] = md("_1_2.liv", 41, "f");
    let diff = recovery_diff(&snapshot(&source()), &snapshot(&target));
    assert_eq!(names(&diff.different), ["_1_2.liv", "segments_5"]);
    assert_eq!(
        names(&diff.identical),
        ["_0.cfe", "_0.cfs", "_0.si", "_1.fdt", "_1.si"]
    );
}

#[test]
fn test_recovery_diff_names_missing_files_and_their_group_different() {
    let target: Vec<_> = source()
        .into_iter()
        .filter(|f| f.name != "_1.fdt")
        .collect();
    let diff = recovery_diff(&snapshot(&source()), &snapshot(&target));
    assert_eq!(names(&diff.missing), ["_1.fdt"]);
    assert_eq!(names(&diff.different), ["_1.si"]);
    let empty = recovery_diff(&snapshot(&source()), &MetadataSnapshot::default());
    assert_eq!(empty.missing.len(), 7);
}

#[test]
fn is_same_compares_length_checksum_and_hash_not_the_version() {
    let a = md("_0.si", 300, "a");
    let mut b = a.clone();
    b.written_by = "9.12.0".to_owned();
    assert!(is_same(&a, &b));
    b.hash = vec![1];
    assert!(!is_same(&a, &b));
    assert!(!is_same(&a, &md("_0.si", 301, "a")));
    assert!(!is_same(&a, &md("_0.si", 300, "z")));
}

#[test]
fn digest_is_javas_base_36() {
    assert_eq!(digest(0), "0");
    assert_eq!(digest(35), "z");
    assert_eq!(digest(36), "10");
    assert_eq!(digest(u64::from(u32::MAX)), "1z141z3");
}

#[test]
fn segment_names_are_lucenes() {
    assert_eq!(segment_name("_0.cfs"), "_0");
    assert_eq!(segment_name("_0_1_Lucene90_0.dvd"), "_0");
    assert_eq!(segment_name("_12_3.liv"), "_12");
    assert_eq!(segment_name("segments_7"), "segments");
    assert_eq!(segment_name("_a"), "_a");
}
