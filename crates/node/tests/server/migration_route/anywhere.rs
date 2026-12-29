//! A cancel or a signal is written into the migration record, so a record
//! changed by another writer while the run waits does not leave the run's
//! last write stuck, a cancel written by another node is taken by the run
//! when it next reads its record, and a record no live run holds is
//! cancelled at once.

use oss_blob::FsStore;
use oss_node::writer::migrate::record;
use oss_testkit::TempDir;

use super::{alias_members, boot, call, indices, wait_for};

const HELD: &str = r#"{"source":"src","target":"dst","wait_for_signal":"go"}"#;

#[test]
fn a_record_another_writer_moved_still_takes_the_runs_cancel() {
    let dir = TempDir::new("migration-moved-record");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // Another writer moves the record under the run.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut moved, at) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    moved.signals.push("unrelated".to_owned());
    assert!(
        record::swap(&store, "", at, &moved)
            .expect("writes")
            .is_some()
    );

    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    let ended = wait_for(&node, "m", "cancelled");
    assert_eq!(ended["signals"][0], "unrelated", "kept: {ended}");
    assert_eq!(alias_members(&node), ["src"]);
}

#[test]
fn a_cancel_written_elsewhere_is_taken_at_the_runs_next_read() {
    let dir = TempDir::new("migration-cancel-elsewhere");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for(&node, "m", "catching_up");
    // Another node wrote the cancel; its nudge never arrived.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut asked, at) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    asked.cancel_requested = true;
    assert!(
        record::swap(&store, "", at, &asked)
            .expect("writes")
            .is_some()
    );

    // The signal makes the run read its record before it fences: it finds
    // the cancel first.
    let s = call(&node, "POST", "/_serverless/migrations/m/_signal/go", None);
    assert_eq!(s.status, 200, "{}", s.text());
    let ended = wait_for(&node, "m", "cancelled");
    assert_eq!(ended["cancel_requested"], true, "{ended}");
    assert_eq!(alias_members(&node), ["src"], "no cutover");
}

#[test]
fn a_cancel_of_a_record_no_live_run_holds_ends_it_at_once() {
    let dir = TempDir::new("migration-cancel-orphan");
    let node = boot(dir.path());
    indices(&node);
    let r = call(&node, "POST", "/_serverless/migrations/m", Some(HELD));
    assert_eq!(r.status, 200, "{}", r.text());
    let running = wait_for(&node, "m", "catching_up");
    // A record that names this process, which runs no such migration: its
    // thread ended before it could write the end.
    let store = FsStore::new(dir.path()).expect("opens");
    let (mut orphan, _) = record::read(&store, "", "m")
        .expect("reads")
        .expect("a record");
    "orphan".clone_into(&mut orphan.id);
    assert!(
        record::create(&store, "", &orphan)
            .expect("writes")
            .is_some()
    );

    let c = call(
        &node,
        "POST",
        "/_serverless/migrations/orphan/_cancel",
        None,
    );
    assert_eq!(c.status, 200, "{}", c.text());
    let r = call(&node, "GET", "/_serverless/migrations/orphan", None);
    assert!(r.text().contains(r#""phase":"cancelled""#), "{}", r.text());
    // The other run, live here, is untouched by it, and a second cancel of
    // the ended record is refused.
    assert_eq!(running["phase"], "catching_up");
    let again = call(
        &node,
        "POST",
        "/_serverless/migrations/orphan/_cancel",
        None,
    );
    assert_eq!(again.status, 409, "{}", again.text());
    let c = call(&node, "POST", "/_serverless/migrations/m/_cancel", None);
    assert_eq!(c.status, 200, "{}", c.text());
    wait_for(&node, "m", "cancelled");
}
