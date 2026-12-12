//! The relost lines' file (docs/specs/ebs-accept, EA-vi-a3).

// ARITH: test sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

fn line(shard: &str) -> String {
    oss_format::holding_line(shard, Some("logs"))
}

#[test]
fn kept_lines_are_read_by_the_next_open_once_a_shard() {
    let dir = oss_testkit::TempDir::new("relost-file");
    let file = RelostFile::open(dir.path()).unwrap();
    assert!(file.lines().is_empty(), "no file, no lines");
    assert!(file.keep(&[line("u1/0"), line("u2/0")]));
    assert!(file.keep(&[line("u2/0")]));
    let again = RelostFile::open(dir.path()).unwrap();
    assert_eq!(again.lines(), [line("u1/0"), line("u2/0")]);
    again.forget(&["u1/0"]).unwrap();
    assert_eq!(
        RelostFile::open(dir.path()).unwrap().lines(),
        [line("u2/0")]
    );
    again.forget(&["u2/0"]).unwrap();
    assert!(
        !dir.path().join(NAME).exists(),
        "an empty list leaves no file"
    );
}

#[test]
fn lines_past_the_bound_are_refused_and_the_file_left_as_it_was() {
    let dir = oss_testkit::TempDir::new("relost-bound");
    let file = RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[line("u0/0")]));
    let many: Vec<String> = (1..=MAX_BYTES / 8)
        .map(|i| line(&format!("u{i}/0")))
        .collect();
    assert!(!file.keep(&many));
    assert_eq!(file.lines(), [line("u0/0")]);
    assert_eq!(
        RelostFile::open(dir.path()).unwrap().lines(),
        [line("u0/0")]
    );
}

#[test]
fn a_file_past_the_bound_is_not_read() {
    let dir = oss_testkit::TempDir::new("relost-big");
    std::fs::write(dir.path().join(NAME), vec![b'x'; MAX_BYTES + 1]).unwrap();
    assert!(RelostFile::open(dir.path()).is_err());
}

#[test]
fn a_write_that_fails_answers_false_and_keeps_nothing_new() {
    let dir = oss_testkit::TempDir::new("relost-fail");
    let file = RelostFile::open(&dir.path().join("missing")).unwrap();
    assert!(!file.keep(&[line("u1/0")]));
    assert!(file.lines().is_empty());
}

#[test]
fn a_bare_line_never_replaces_one_naming_its_index() {
    let dir = oss_testkit::TempDir::new("relost-bare");
    let file = RelostFile::open(dir.path()).unwrap();
    assert!(file.keep(&[line("u1/0")]));
    assert!(file.keep(&[oss_format::holding_line("u1/0", None)]));
    assert_eq!(
        RelostFile::open(dir.path()).unwrap().lines(),
        [line("u1/0")]
    );
}
