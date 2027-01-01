//! docs/specs/serverless-clusters AC-42: a run posts the names it sealed
//! while its move is frozen, and the source's automatic retire reads those
//! names instead of paging the catalog.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{map, send};
use crate::serverless_clusters_retire_job::{boot, flipped_at, json, ok, slots};

// AC-42
#[test]
fn the_retire_reads_the_names_its_run_posted() {
    retired_from_posted_names(false);
}

// AC-42
#[test]
fn a_part_missing_turns_the_retire_to_the_catalog() {
    retired_from_posted_names(true);
}

/// A move whose run posts `tenant-42_x` alone as its only part or, when
/// `gap`, `tenant-42_y` (not sealed) as part 0 and `tenant-42_x` as part 2
/// with no part 1, retired by the automatic job.
fn retired_from_posted_names(gap: bool) {
    let dir = TempDir::new("move-names");
    let a = boot(dir.path());
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    let slot = oss_format::slot_of(oss_format::tenant_key("tenant-42_x", "_"));
    let elsewhere = (0..1000)
        .map(|n| format!("tenant-{n}_x"))
        .find(|name| oss_format::slot_of(oss_format::tenant_key(name, "_")) != slot)
        .expect("a name in another slot");
    map(&a, "a", &origins, &slots(1, slot, "a"));
    for name in ["tenant-42_x", "tenant-42_w", "tenant-42_y"] {
        ok(&a, "PUT", &format!("/{name}"), None);
    }
    let taken = ok(
        &a,
        "POST",
        &format!("/_serverless/slot_moves/_record?lo={slot}&hi={slot}&target=b&run=r1"),
        None,
    );
    let id = json(&taken)["id"].as_str().expect("id").to_owned();
    let post = |run: &str, part: &str, names: &str| {
        let path = format!("/_serverless/slot_moves/_record/_names?id={id}&run={run}&part={part}");
        send(&a, "POST", &path, Some(&format!(r#"{{"names":{names}}}"#)))
    };
    // Moving, not frozen: no names yet.
    let (status, text) = post("r1", "0&last=true", r#"["tenant-42_x"]"#);
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, &slots(2, slot, "a>b"));
    map(&a, "a", &origins, &slots(3, slot, "a>b!"));
    let stepped = |step: &str| {
        let path = format!("/_serverless/slot_moves/_record/_step?id={id}&run=r1&step={step}");
        ok(&a, "POST", &path, None)
    };
    stepped("frozen");
    let seal = "/_serverless/slot_moves/_seal?index=";
    for name in ["tenant-42_x", "tenant-42_w"] {
        ok(&a, "POST", &format!("{seal}{name}&move={id}"), None);
    }
    // Refused: another run, a name outside the span, a body that names
    // nothing.
    assert_eq!(post("r2", "0", r#"["tenant-42_x"]"#).0, 409);
    assert_eq!(post("r1", "0", &format!(r#"["{elsewhere}"]"#)).0, 400);
    assert_eq!(post("r1", "0", "[]").0, 400);
    // Posted: tenant-42_x alone, so the retire leaves tenant-42_w, which a
    // walk of the catalog would retire.
    if gap {
        assert_eq!(post("r1", "0", r#"["tenant-42_y"]"#).0, 200);
    }
    let last = if gap { "2&last=true" } else { "0&last=true" };
    let (status, text) = post("r1", last, r#"["tenant-42_x"]"#);
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        json(&text)["names"]["parts"],
        if gap { 3 } else { 1 },
        "{text}"
    );
    assert_eq!(json(&text)["names"]["done"], true, "{text}");
    // Asked again, the same part is answered; other names in it are not.
    assert_eq!(post("r1", last, r#"["tenant-42_x"]"#).0, 200);
    assert_eq!(post("r1", last, r#"["tenant-42_w"]"#).0, 409);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let long_ago = now.saturating_sub(4_000_000);
    let flipped = slots(4, slot, &format!("b@{long_ago}"));
    map(&a, "a", &origins, &flipped);
    stepped("flipped");
    // Flipped: no more names.
    assert_eq!(post("r1", last, r#"["tenant-42_x"]"#).0, 409);
    flipped_at(dir.path(), long_ago);
    map(&a, "a", &origins, &flipped.replacen('4', "5", 1));
    let record = format!("/_serverless/slot_moves/_record?id={id}");
    let started = Instant::now();
    let ended = loop {
        let read = json(&ok(&a, "GET", &record, None));
        if read["step"] == "retired" {
            break read;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "not retired: {read}"
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    // With a part missing, the walk retires both names sealed for it.
    assert_eq!(
        ended["retire"]["retired"],
        if gap { 2 } else { 1 },
        "{ended}"
    );
    // tenant-42_y, read in part 0 and again by the walk, is left once.
    assert_eq!(ended["retire"]["left"], u64::from(gap), "{ended}");
    let gone = ok(
        &a,
        "POST",
        "/_serverless/slot_moves/_retire?index=tenant-42_x",
        None,
    );
    assert_eq!(json(&gone)["retired"], false, "{gone}");
    // The index not posted was still held here, unless the walk retired it.
    let path = "/_serverless/slot_moves/_retire?index=tenant-42_w";
    let late = ok(&a, "POST", path, None);
    assert_eq!(json(&late)["retired"], !gap, "{late}");
}
