//! docs/specs/ebs-open-items AC-1: a writer paused between its gate and
//! its swap never publishes a commit counting a drained node that other
//! holders were not asked to keep.

use super::*;

/// What a look finds when the shard has published nothing.
fn unpublished() -> Look {
    Look::Commit {
        term: 0,
        generation: 0,
        files: Arc::from(Vec::new()),
        on_disks: None,
    }
}

// docs/specs/ebs-open-items AC-1
#[test]
fn a_first_commit_kept_here_is_asked_of_others_before_the_release() {
    // A writer's first commit, gated over the absent register, is kept
    // here; the writer pauses past the barrier.
    let link = Link::confirming();
    let (run, held, commits) = one(vec![unpublished()], &link);
    held.keep("u1/0", (3, 0), files(2));
    run.drain.run();
    assert_eq!(link.keys(), [(3, 0)], "asked before the release");
    assert_eq!(link.sent()[0].1.files, files(2).to_vec());
    assert_eq!(held.released(), ["u1/0"]);
    assert_eq!(commits.reads.load(Ordering::SeqCst), 2);

    // Nobody keeps it: the shard waits, its pins kept.
    let link = Link::new(Box::new(|_, _| {
        CopyConfirmResponse::Refused(Refusal::NoRoom)
    }));
    let (run, held, _) = one(vec![unpublished()], &link);
    held.keep("u1/0", (3, 0), files(2));
    assert_eq!(
        run.drain.evacuate("u1/0", Some("logs")),
        Err(Waiting::Fleet)
    );
    assert!(held.released().is_empty());

    // Nothing published and nothing kept: gone, with no ask and one look
    // (the list repair asks for an unpublished shard is this one too).
    let link = Link::confirming();
    let (run, held, commits) = one(vec![unpublished()], &link);
    assert_eq!(run.drain.evacuate("u1/0", Some("logs")), Ok(()));
    assert!(link.keys().is_empty());
    assert_eq!(
        commits.reads.load(Ordering::SeqCst),
        1,
        "one look, as before"
    );
    assert_eq!(held.released(), ["u1/0"]);
}

// docs/specs/ebs-open-items AC-1
#[test]
fn a_paused_writers_set_at_the_registers_generation_is_asked_under_any_term() {
    // `one` answers quiet as a restarted drainer does (no confirmation
    // remembered, `Duration::MAX`, so the barrier passes at once): the
    // replayed pins are what protect the commit.
    let link = Link::confirming();
    let (run, held, _) = one(vec![commit(1, 5)], &link);
    let next: Arc<[CopyFile]> = vec![CopyFile {
        key: "seg/next".to_owned(),
        offset: 0,
        len: 3,
    }]
    .into();
    // Same term: joins the published list. Another term (a deposed
    // writer's CAS can still win): asked on its own.
    held.keep("u1/0", (1, 5), Arc::clone(&next));
    held.keep("u1/0", (2, 5), files(3));
    run.drain.run();
    assert_eq!(link.keys(), [(1, 5), (2, 5)]);
    let sent = link.sent();
    assert!(sent[0].1.files.contains(&next[0]), "{:?}", sent[0].1.files);
    assert_eq!(held.released(), ["u1/0"]);
}
