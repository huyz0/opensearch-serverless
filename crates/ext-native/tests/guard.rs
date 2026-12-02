//! The crash-loop guard (docs/specs/plugin-system AC-30): a process killed
//! with a plugin active leaves its marker, two such starts in a row refuse the
//! plugin under the same entry, a changed entry or a clean start clears the
//! count, and a clean shutdown removes the markers.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use oss_ext_native::guard::{CrashGuard, STRIKES};

fn scratch(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "oss-guard-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ))
}

/// One run of a node: judged at start, then called (marked), then it either
/// shuts down cleanly or dies.
fn run(guard: &CrashGuard, entry: &str, clean: bool) -> bool {
    let admitted = guard.admit("echo", entry);
    if admitted {
        guard.mark("echo", entry);
        if clean {
            guard.release();
        }
    }
    admitted
}

#[test]
fn two_unclean_exits_in_a_row_refuse_the_plugin_until_its_entry_changes() {
    assert_eq!(STRIKES, 2);
    let guard = CrashGuard::new(scratch("strikes"));
    assert!(run(&guard, "h1", false), "first start: nothing known");
    assert!(run(&guard, "h1", false), "one crash: still loads");
    assert!(!run(&guard, "h1", false), "two in a row: crashed twice");
    assert!(
        !run(&guard, "h1", true),
        "stays refused while the entry is the same"
    );
    assert!(run(&guard, "h2", false), "a changed entry clears it");
    assert!(run(&guard, "h2", true), "one crash under h2");
    assert!(
        run(&guard, "h2", false),
        "a clean run in between resets the count"
    );
    assert!(run(&guard, "h2", false), "one crash again");
    assert!(!run(&guard, "h2", false), "two in a row again");
}

#[test]
fn a_marker_left_under_another_entry_counts_nothing() {
    let guard = CrashGuard::new(scratch("other"));
    assert!(run(&guard, "h1", false));
    assert!(run(&guard, "h1", false));
    // The entry changed between the crashes: the count starts again.
    assert!(run(&guard, "h2", false));
    assert!(run(&guard, "h2", false));
    assert!(!run(&guard, "h2", false));
}

#[test]
fn a_plugin_admitted_but_never_called_leaves_no_marker() {
    let guard = CrashGuard::new(scratch("idle"));
    for _ in 0..3 {
        assert!(
            guard.admit("echo", "h1"),
            "never called: a crash is not its"
        );
    }
    assert!(!guard.dir().exists(), "nothing written for an idle plugin");
}

#[test]
fn a_clean_shutdown_removes_every_marker_and_only_markers() {
    let guard = CrashGuard::new(scratch("release"));
    assert_eq!(guard.release(), 0, "no directory: nothing to remove");
    guard.mark("a", "h");
    guard.mark("b", "h");
    let markers = || {
        std::fs::read_dir(guard.dir())
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "active"))
            .count()
    };
    assert_eq!(markers(), 2);
    std::fs::write(guard.dir().join("keep.strikes"), "h 1").unwrap();
    assert_eq!(guard.release(), 2);
    assert_eq!(markers(), 0);
    assert!(guard.dir().join("keep.strikes").exists());
}

#[test]
fn an_unreadable_or_oversized_record_reads_as_none() {
    let guard = CrashGuard::new(scratch("junk"));
    assert!(run(&guard, "h1", false));
    assert!(run(&guard, "h1", false));
    // Overwrite the strike record with junk: it reads as no record.
    for entry in std::fs::read_dir(guard.dir()).unwrap().flatten() {
        if entry.path().extension().is_some_and(|x| x == "strikes") {
            std::fs::write(entry.path(), "x".repeat(4096)).unwrap();
        }
    }
    assert!(
        run(&guard, "h1", false),
        "junk is no strike; the marker is one"
    );
    assert!(!run(&guard, "h1", false));
    // A record of exactly the file bound is still read.
    for entry in std::fs::read_dir(guard.dir()).unwrap().flatten() {
        if entry.path().extension().is_some_and(|x| x == "strikes") {
            let text = format!("h1 {:0>125}", 2);
            assert_eq!(text.len(), 128);
            std::fs::write(entry.path(), text).unwrap();
        }
    }
    assert!(!guard.admit("echo", "h1"), "a 128-byte record is read");
}

#[test]
fn ids_are_hashed_into_file_names() {
    let guard = CrashGuard::new(scratch("ids"));
    guard.mark("../../etc/x", "h");
    let names: Vec<_> = std::fs::read_dir(guard.dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 1);
    assert_eq!(names[0].len(), 32 + ".active".len(), "{names:?}");
}

const CHILD: &str = "OSS_GUARD_CHILD_DIR";

/// Run as a child by the next test: marks the plugin active, then waits to
/// be killed. In a normal run it does nothing.
#[test]
fn child_marks_and_waits_to_be_killed() {
    let Ok(dir) = std::env::var(CHILD) else {
        return;
    };
    let guard = CrashGuard::new(dir);
    assert!(guard.admit("echo", "h1"));
    guard.mark("echo", "h1");
    std::fs::write(guard.dir().join("ready"), "").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

fn killed_child(dir: &std::path::Path) {
    let ready = dir.join("ready");
    let _ = std::fs::remove_file(&ready);
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "child_marks_and_waits_to_be_killed",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD, dir)
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !ready.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the child never marked"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap(); // SIGKILL: no shutdown code runs.
    child.wait().unwrap();
}

#[test]
fn a_process_killed_with_the_plugin_active_counts_and_twice_refuses_it() {
    let dir = scratch("sigkill");
    let guard = CrashGuard::new(&dir);
    killed_child(&dir);
    assert!(guard.dir().exists());
    killed_child(&dir);
    assert!(!guard.admit("echo", "h1"), "crashed twice");
    assert!(guard.admit("echo", "h2"), "a changed entry clears it");
}

/// The constructors and init of a library run with its marker in place, so a
/// crash there counts as one in a call does; a load that returns leaves no
/// marker, so a plugin loaded and never called still costs nothing.
#[test]
fn a_load_runs_marked_and_leaves_no_marker_when_it_returns() {
    let guard = CrashGuard::new(scratch("loading"));
    assert!(guard.admit("echo", "h1"));
    let markers = |g: &CrashGuard| {
        std::fs::read_dir(g.dir())
            .map(|d| {
                d.flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "active"))
                    .count()
            })
            .unwrap_or(0)
    };
    let during = guard.while_loading("echo", "h1", || markers(&guard));
    assert_eq!(during, 1, "marked while loading");
    assert_eq!(markers(&guard), 0, "unmarked once loaded");
    // A process that died inside the load leaves the marker: the next start
    // counts it.
    guard.mark("echo", "h1");
    assert!(guard.admit("echo", "h1"), "one strike still loads");
    guard.mark("echo", "h1");
    assert!(!guard.admit("echo", "h1"), "two refuse it");
}
