//! docs/specs/ebs-accept AC-7 (EA-vi-e): the search asked again on the newest
//! commit, and what it counts.

use std::cell::{Cell, RefCell};

use oss_reader::failure::{Failure, NO_SHARD_AVAILABLE, SearchError};

use super::retry_on_newest;
use crate::local_copy::OlderCommit;

fn no_holder() -> Box<SearchError> {
    Box::new(SearchError::request(
        503,
        Failure::opensearch(NO_SHARD_AVAILABLE, "no holder"),
    ))
}

fn other() -> Box<SearchError> {
    Box::new(SearchError::request(
        500,
        Failure::opensearch("exception", "broken"),
    ))
}

/// What a retry did: its answer, the counts it made, and how often it
/// reopened and asked again.
struct Ran {
    out: Result<&'static str, Box<SearchError>>,
    counts: Vec<OlderCommit>,
    reopened: u8,
    asked: u8,
}

fn run(
    error: Box<SearchError>,
    reopen: Result<Option<u8>, Box<SearchError>>,
    again: Result<&'static str, Box<SearchError>>,
) -> Ran {
    let counts = RefCell::new(Vec::new());
    let (reopened, asked) = (Cell::new(0u8), Cell::new(0u8));
    let out = retry_on_newest(
        error,
        || {
            reopened.set(reopened.get().saturating_add(1));
            reopen
        },
        |_| {
            asked.set(asked.get().saturating_add(1));
            again
        },
        &|what| counts.borrow_mut().push(what),
    );
    Ran {
        out,
        counts: counts.into_inner(),
        reopened: reopened.get(),
        asked: asked.get(),
    }
}

#[test]
fn a_search_no_holder_answered_is_asked_again_on_a_newer_commit_and_counted() {
    let ran = run(no_holder(), Ok(Some(2)), Ok("hits"));
    assert_eq!(ran.out.expect("answered"), "hits");
    assert_eq!(
        ran.counts,
        [
            OlderCommit::Unanswered,
            OlderCommit::Retried,
            OlderCommit::Answered
        ]
    );
    assert_eq!(
        (ran.reopened, ran.asked),
        (1, 1),
        "reopened once, asked once"
    );
}

#[test]
fn the_retry_is_one_and_its_failure_is_the_answer() {
    let ran = run(no_holder(), Ok(Some(2)), Err(no_holder()));
    assert!(ran.out.expect_err("failed").is_no_holder());
    assert_eq!(ran.counts, [OlderCommit::Unanswered, OlderCommit::Retried]);
    assert_eq!(
        (ran.reopened, ran.asked),
        (1, 1),
        "never asked a second time"
    );
}

#[test]
fn the_newest_commit_failing_is_no_older_commit_failure() {
    let ran = run(no_holder(), Ok(None), Ok("never"));
    assert!(ran.out.expect_err("failed").is_no_holder());
    assert!(ran.counts.is_empty(), "{:?}", ran.counts);
    assert_eq!((ran.reopened, ran.asked), (1, 0), "nothing newer to ask");
}

#[test]
fn only_a_read_no_holder_answered_is_retried() {
    let ran = run(other(), Ok(Some(2)), Ok("never"));
    assert_eq!(ran.out.expect_err("failed").status, 500);
    assert!(ran.counts.is_empty());
    assert_eq!((ran.reopened, ran.asked), (0, 0), "not even reopened");
}

#[test]
fn a_reopen_that_fails_answers_its_own_error() {
    let ran = run(no_holder(), Err(other()), Ok("never"));
    assert_eq!(ran.out.expect_err("failed").status, 500);
    assert!(ran.counts.is_empty());
    assert_eq!((ran.reopened, ran.asked), (1, 0));
}
