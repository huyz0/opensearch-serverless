//! docs/specs/ebs-snapshots AC-9: a snapshot of an `ebs` index whose
//! bucket holds no segment object, taken on a booted three-zone fleet: the
//! take puts compact blobs of the commit's files in the bucket from the
//! nodes holding them, a second take puts none, a take after a later
//! commit puts only what that commit adds, a restore without an override
//! is refused 501 naming it, and a restore as `hybrid` of the later take
//! serves both commits' documents after the source index is gone.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use ebs_rig::{ebs_fleet, until};

const REPO: &str =
    r#"{"type":"fs","settings":{"location":"x","remote_store_index_shallow_copy":true}}"#;
const TAKE: &str = r#"{"indices":"kept"}"#;
const ON: &str = r#"{"persistent":{"serverless.snapshots.take.ebs.enabled":true}}"#;

/// The segment blobs under `kept`'s shards, the fs store's own lock
/// files left out.
fn segment_blobs(root: &std::path::Path) -> Vec<String> {
    support::segment_objects(root, "kept")
        .into_iter()
        .filter(|p| !p.rsplit('/').next().is_some_and(|n| n.starts_with('.')))
        .collect()
}

#[test]
fn an_ebs_index_is_snapshotted_from_holders_and_restored_as_hybrid() {
    let fleet = ebs_fleet(3);
    let node = |i: usize| fleet.nodes[i].as_ref().expect("running");
    let addr = node(fleet.writer).addr();
    let call = |method: &str, path: &str, body: Option<&str>| {
        support::request(addr, method, path, body.map(str::as_bytes))
    };
    let repo = call("PUT", "/_snapshot/backups", Some(REPO));
    assert_eq!(repo.status, 200, "{}", repo.text());
    let off = call(
        "PUT",
        "/_snapshot/backups/s0?wait_for_completion=true",
        Some(TAKE),
    );
    assert_eq!(off.status, 501, "the switch is off: {}", off.text());
    assert!(support::segment_objects(&fleet.root, "kept").is_empty());

    let set = call("PUT", "/_cluster/settings", Some(ON));
    assert_eq!(set.status, 200, "{}", set.text());
    let mut taken = String::new();
    assert!(
        until(30, || {
            let put = call(
                "PUT",
                "/_snapshot/backups/s1?wait_for_completion=true",
                Some(TAKE),
            );
            taken = put.text();
            put.status == 200
        }),
        "never taken: {taken}"
    );
    assert!(taken.contains(r#""state":"SUCCESS""#), "{taken}");
    let blobs = segment_blobs(&fleet.root);
    assert!(!blobs.is_empty(), "the take put the commit's blobs");
    assert!(
        blobs.iter().all(|b| b.ends_with(".seg") && b.contains('~')),
        "only the take's compact blobs: {blobs:?}"
    );

    let again = call(
        "PUT",
        "/_snapshot/backups/s2?wait_for_completion=true",
        Some(TAKE),
    );
    assert_eq!(again.status, 200, "{}", again.text());
    assert_eq!(
        segment_blobs(&fleet.root),
        blobs,
        "a second take puts nothing new"
    );

    // A later commit: the first commit's blob still carries its commit
    // point, which the new commit no longer names.
    let second = call("PUT", "/kept/_doc/2?refresh=true", Some(r#"{"n":2}"#));
    assert!((200..300).contains(&second.status), "{}", second.text());
    // The commit is published a moment after the refresh: take until a
    // take captures it.
    let (mut later, mut name, mut tries) = (String::new(), String::new(), 0);
    let mut after = blobs.clone();
    // A take that finds blobs present waits out the janitor's fence (20 s).
    assert!(
        until(120, || {
            tries += 1;
            name = format!("s{}", tries + 2);
            let put = call(
                "PUT",
                &format!("/_snapshot/backups/{name}?wait_for_completion=true"),
                Some(TAKE),
            );
            later = put.text();
            after = segment_blobs(&fleet.root);
            put.status == 200 && after.len() > blobs.len()
        }),
        "never taken after the later commit: {later} {after:?}"
    );
    assert!(later.contains(r#""state":"SUCCESS""#), "{later}");
    assert!(
        blobs.iter().all(|b| after.contains(b)),
        "the later take keeps the earlier blobs: {blobs:?} {after:?}"
    );

    let plain = call(
        "POST",
        &format!("/_snapshot/backups/{name}/_restore?wait_for_completion=true"),
        Some(r#"{"indices":"kept","rename_pattern":"kept","rename_replacement":"copy"}"#),
    );
    assert_eq!(plain.status, 501, "{}", plain.text());
    assert!(plain.text().contains("index_settings"), "{}", plain.text());
    let restored = call(
        "POST",
        &format!("/_snapshot/backups/{name}/_restore?wait_for_completion=true"),
        Some(
            r#"{"indices":"kept","rename_pattern":"kept","rename_replacement":"copy","index_settings":{"index.serverless.storage.mode":"hybrid"}}"#,
        ),
    );
    assert_eq!(restored.status, 200, "{}", restored.text());
    let gone = call("DELETE", "/kept", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    let mut got = String::new();
    assert!(
        until(30, || {
            got = call("GET", "/copy/_doc/1", None).text();
            got.contains(r#""found":true"#)
        }),
        "the restored index serves the document: {got}"
    );
    let two = call("GET", "/copy/_doc/2", None).text();
    assert!(two.contains(r#""found":true"#), "and the later one: {two}");
}
