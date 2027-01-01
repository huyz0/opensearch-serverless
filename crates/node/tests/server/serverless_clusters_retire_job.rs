//! docs/specs/serverless-clusters AC-40: the source's automatic retire
//! deletes the copies its move's seal names once the move is recorded
//! flipped and the hold passed, leaves every other name in the span, and
//! ends the move's record retired with what it left.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oss_blob::{BlobStore, FsStore, SwapOutcome};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{map, send};

pub(crate) fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// A node whose view of the live members refreshes fast, so it is the
/// retire job's designated node within a second.
pub(crate) fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "na",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_JANITOR_EVERY_MS" => "200",
                "OSS_LEASE_REFRESH_MS" => "200",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The slots value with `slot` as `placed` and every other slot `a`'s.
pub(crate) fn slots(epoch: u32, slot: u16, placed: &str) -> String {
    let mut ranges = Vec::new();
    if slot > 0 {
        ranges.push(format!("0-{}=a", slot.saturating_sub(1)));
    }
    ranges.push(format!("{slot}-{slot}={placed}"));
    if slot < 16_383 {
        ranges.push(format!("{}-16383=a", slot.saturating_add(1)));
    }
    format!("{epoch};_;{}", ranges.join(";"))
}

pub(crate) fn ok(node: &Node, method: &str, path: &str, body: Option<&str>) -> String {
    let (status, text) = send(node, method, path, body);
    assert_eq!(status, 200, "{method} {path}: {text}");
    text
}

/// Sets the open register's `flip_millis` to `at`, as a flip that long ago.
pub(crate) fn flipped_at(root: &std::path::Path, at: u128) {
    let store = FsStore::new(root).expect("store");
    let mut buf = vec![0u8; 64 << 10];
    let read = store
        .read_register("slot-moves/open", &mut buf)
        .expect("reads")
        .expect("an open register");
    let text = String::from_utf8_lossy(&buf[..read.len]).into_owned();
    let key = "\"flip_millis\":";
    let (head, tail) = text.split_at(text.find(key).expect("flip_millis"));
    let tail = tail.trim_start_matches(key);
    let rest = tail.trim_start_matches(|c: char| c.is_ascii_digit());
    let changed = format!("{head}{key}{at}{rest}");
    let outcome = store
        .swap_register("slot-moves/open", read.generation, changed.as_bytes())
        .expect("swaps");
    assert!(matches!(outcome, SwapOutcome::Applied(_)), "{outcome:?}");
}

// AC-40
#[test]
fn a_flipped_moves_copies_are_retired_once_the_hold_passed() {
    let dir = TempDir::new("retire-job");
    let a = boot(dir.path());
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    let slot = oss_format::slot_of(oss_format::tenant_key("tenant-42_x", "_"));
    let elsewhere = (0..1000)
        .map(|n| format!("tenant-{n}_x"))
        .find(|name| oss_format::slot_of(oss_format::tenant_key(name, "_")) != slot)
        .expect("a name in another slot");
    map(&a, "a", &origins, &slots(1, slot, "a"));
    for name in [
        "tenant-42_x",
        "tenant-42_y",
        "tenant-42_z",
        elsewhere.as_str(),
    ] {
        ok(&a, "PUT", &format!("/{name}"), None);
    }
    ok(&a, "PUT", "/tenant-42_z/_alias/tenant-42_all", None);
    let taken = ok(
        &a,
        "POST",
        &format!("/_serverless/slot_moves/_record?lo={slot}&hi={slot}&target=b&run=r1"),
        None,
    );
    let id = json(&taken)["id"].as_str().expect("id").to_owned();
    map(&a, "a", &origins, &slots(2, slot, "a>b"));
    map(&a, "a", &origins, &slots(3, slot, "a>b!"));
    let stepped = |step: &str| {
        let path = format!("/_serverless/slot_moves/_record/_step?id={id}&run=r1&step={step}");
        ok(&a, "POST", &path, None)
    };
    stepped("frozen");
    let seal = "/_serverless/slot_moves/_seal?index=";
    ok(&a, "POST", &format!("{seal}tenant-42_x&move={id}"), None);
    ok(&a, "POST", &format!("{seal}tenant-42_y"), None);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let long_ago = now - 4_000_000;
    let flipped = slots(4, slot, &format!("b@{long_ago}"));
    map(&a, "a", &origins, &flipped);
    stepped("flipped");
    // The names a still holds in the slot, now b's.
    let held = || {
        let path = format!("/_serverless/slot_moves/_names?target=b&lo={slot}&hi={slot}");
        json(&ok(&a, "GET", &path, None))["names"].to_string()
    };
    // Flipped just now: the hold keeps every copy.
    std::thread::sleep(Duration::from_secs(2));
    let record = format!("/_serverless/slot_moves/_record?id={id}");
    let waiting = json(&ok(&a, "GET", &record, None));
    assert_eq!(waiting["step"], "flipped", "{waiting}");
    // Flipped long ago, and the map moves on: the job retires.
    flipped_at(dir.path(), long_ago);
    map(&a, "a", &origins, &flipped.replacen('4', "5", 1));
    let deadline = Instant::now() + Duration::from_secs(60);
    let ended = loop {
        let read = json(&ok(&a, "GET", &record, None));
        if read["retire"]["walked"] == true {
            break read;
        }
        assert!(Instant::now() < deadline, "not walked: {read}");
        std::thread::sleep(Duration::from_millis(200));
    };
    // An index sealed for no move was left: the move stays open, retiring.
    assert_eq!(ended["step"], "retiring", "{ended}");
    assert_eq!(ended["retire"]["retired"], 1, "{ended}");
    assert_eq!(ended["retire"]["left"], 3, "{ended}");
    assert_eq!(ended["retire"]["sealed_left"], 1, "{ended}");
    let left = ended["retire"]["left_names"].to_string();
    for name in ["tenant-42_y", "tenant-42_z", "tenant-42_all"] {
        assert!(left.contains(name), "{name}: {ended}");
    }
    assert!(
        ended["run"]
            .as_str()
            .unwrap_or_default()
            .starts_with("auto-"),
        "{ended}"
    );
    // Gone: the manual retire finds no such index (the name stays listed
    // until its tombstone is swept).
    let again = ok(
        &a,
        "POST",
        "/_serverless/slot_moves/_retire?index=tenant-42_x",
        None,
    );
    assert_eq!(json(&again)["retired"], false, "{again}");
    let names = held();
    for kept in ["tenant-42_y", "tenant-42_z"] {
        assert!(names.contains(kept), "{kept}: {names}");
    }
    ok(&a, "GET", &format!("/{elsewhere}"), None);
    // AC-41: a move still open is not acknowledged.
    let acknowledge = format!("/_serverless/slot_moves/_record/_acknowledge?id={id}");
    let (status, text) = send(&a, "POST", &acknowledge, None);
    assert_eq!(status, 409, "{text}");
    // An administrator retires what was left and ends the move.
    let gone = ok(
        &a,
        "POST",
        "/_serverless/slot_moves/_retire?index=tenant-42_y",
        None,
    );
    assert_eq!(json(&gone)["retired"], true, "{gone}");
    let taken = format!("/_serverless/slot_moves/_record?lo={slot}&hi={slot}&target=b&run=admin");
    ok(&a, "POST", &taken, None);
    let path = format!("/_serverless/slot_moves/_record/_step?id={id}&run=admin&step=retired");
    ok(&a, "POST", &path, None);
    // AC-41: it ended retired with names left, so it stays listed and
    // health warns of it, until an administrator acknowledges it.
    let open = json(&ok(&a, "GET", "/_serverless/slot_moves/_record", None));
    assert_eq!(open["moves"][0]["step"], "retired", "{open}");
    assert_eq!(open["moves"][0]["format"], 2, "{open}");
    let health = json(&ok(&a, "GET", "/_cluster/health", None));
    let warned = &health["serverless_warnings"]["slot_moves"]["left"][0];
    assert_eq!(warned["id"], id.as_str(), "{health}");
    assert_eq!(warned["left"], 3, "{health}");
    let acked = json(&ok(&a, "POST", &acknowledge, None));
    assert_eq!(acked["step"], "retired", "{acked}");
    // The open moves are empty: the record ended; asked again, the
    // acknowledge answers the ended record.
    let open = json(&ok(&a, "GET", "/_serverless/slot_moves/_record", None));
    assert_eq!(open["moves"], serde_json::json!([]), "{open}");
    let again = json(&ok(&a, "POST", &acknowledge, None));
    assert_eq!(again, acked);
    let record = json(&ok(
        &a,
        "GET",
        &format!("/_serverless/slot_moves/_record?id={id}"),
        None,
    ));
    assert_eq!(record, acked);
    // Health shows the read it kept (one read a period), until the period ends.
    let kept = json(&ok(&a, "GET", "/_cluster/health", None));
    assert_eq!(kept["serverless_warnings"], health["serverless_warnings"]);
}
