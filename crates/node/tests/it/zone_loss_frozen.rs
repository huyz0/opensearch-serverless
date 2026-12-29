//! docs/specs/zone-loss-takeover AC-8 (Z4): a whole zone stops answering
//! the way a zone that loses power does. Its three nodes are processes stopped
//! with SIGSTOP, so their sockets stay open and every call to them waits out
//! its timeout: nothing is refused, and early revoke never fires. Six
//! in-process survivors in two other zones keep taking writes for a shard the
//! stopped zone owned, the owner's lease is revoked by a verdict before it
//! would run out, and a zone verdict takes the stopped zone's one slot. The
//! run with each heartbeat mode is measured by an ignored test; its numbers
//! are in the spec's RESULTS.md.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]

use crate::proc_rig;
use crate::suite_rig;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use proc_rig::spawn;
use suite_rig::{Cluster, Reply, wait_for};

/// The default lease lifetime: the zone verdict's gain is a share of it.
const TTL_MS: u64 = 60_000;
/// The skew margin (a 32nd of the lifetime): a lease holder stops that long
/// before its expiry, and a forward judges an owner gone that long after it.
const SKEW_MS: u64 = TTL_MS / 32;

fn now_millis() -> u64 {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch");
    u64::try_from(since.as_millis()).expect("fits")
}

fn doc(id: &str) -> String {
    format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n")
}

fn created(reply: &Reply) -> bool {
    reply.status == 200 && reply.text().contains("\"errors\":false")
}

/// The number after `"field":` in `text`.
fn number(text: &str, field: &str) -> Option<u64> {
    let (_, rest) = text.split_once(&format!("\"{field}\":"))?;
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// What one run saw, in milliseconds after the zone stopped.
#[derive(Debug)]
struct Seen {
    /// The owner's expiry less the skew margin: when the owner would have
    /// stopped itself had it been running.
    runs_out: u64,
    /// When the owner's lease first read as revoked, if it did.
    revoked: Option<u64>,
    /// When a write through a survivor was first acknowledged.
    resumed: u64,
    /// When the verdict register first named the stopped zone, if it did.
    zone_slot: Option<u64>,
    /// Whether the verdict register named the stopped zone once the writes
    /// resumed (a slot taken after the watcher stopped looking).
    zone_named_at_end: bool,
    /// The latest of the stopped zone-mates' run-outs (as `runs_out`), 0
    /// when only the owner stopped.
    zone_runs_out: u64,
    /// Verdicts the survivors' node stats count (`serverless_cost.heartbeat`).
    counted_verdicts: u64,
    /// Writes refused while the zone was stopped.
    #[allow(dead_code)] // Printed by the measurement.
    refused: u32,
}

/// Boots the zone `c` processes and six survivors under heartbeat `mode`
/// (`zone` sets the zone verdict), stops zone `c` (or, unless
/// `whole_zone`, only the owner), writes through a survivor until the owner
/// is replaced and its lease revoked or run out, resumes what it stopped and
/// checks that every acknowledged write is counted once.
fn run(mode: &str, zone: bool, whole_zone: bool) -> Seen {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting("serverless.lease.heartbeat", mode);
    cluster.put_setting(
        "serverless.lease.heartbeat.zone_verdict",
        if zone { "true" } else { "false" },
    );
    // The owner starts alone, so it takes the shard.
    let owner = spawn(&cluster, "p1", "c");
    let made = owner.call(
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let mut acked = BTreeSet::new();
    wait_for("the owner takes a write", 30, || {
        created(&owner.call("POST", "/_bulk", Some(&doc("d0"))))
    });
    acked.insert("d0".to_owned());
    assert_eq!(cluster.owner_id("logs", 0).as_deref(), Some("p1"));
    let others = [spawn(&cluster, "p2", "c"), spawn(&cluster, "p3", "c")];
    let mut survivors = Vec::new();
    // Six survivors: a verdict needs three answers from probes outside the
    // suspect's ring of three watchers, and a zone is judged lost only when
    // two of its other nodes are among the sampled peers outside that ring.
    for (id, z) in [
        ("a1", "a"),
        ("a2", "a"),
        ("a3", "a"),
        ("b1", "b"),
        ("b2", "b"),
        ("b3", "b"),
    ] {
        cluster.set("OSS_NODE_ATTR_ZONE", z);
        survivors.push(cluster.add(id));
    }
    let s0 = survivors[0];
    wait_for("every survivor sees nine nodes", 60, || {
        survivors.iter().all(|&s| cluster.nodes_seen(s) == 9)
    });
    wait_for("a survivor's write reaches the owner", 30, || {
        created(&cluster.call(s0, "POST", "/_bulk", Some(&doc("d1"))))
    });
    acked.insert("d1".to_owned());
    // A node says it answers heartbeats at its first renewal after it reads
    // the mode, and the others see that at their next lease refresh: wait
    // until every lease says so, then a refresh period (a third of the
    // lifetime) and two ping rounds, so each watcher has heard the nodes it
    // watches.
    let ids = ["p1", "p2", "p3", "a1", "a2", "a3", "b1", "b2", "b3"];
    wait_for("every lease answers heartbeats", 90, || {
        mode == "off"
            || ids.iter().all(|id| {
                cluster
                    .register_text(&format!("cluster/members/lease-{id}"))
                    .is_some_and(|l| l.contains("\"heartbeat\""))
            })
    });
    std::thread::sleep(Duration::from_millis(TTL_MS / 3).saturating_add(Duration::from_secs(11)));

    let lease_key = "cluster/members/lease-p1";
    let stopping = if whole_zone {
        &others[..]
    } else {
        &others[..0]
    };
    owner.signal("STOP");
    for other in stopping {
        other.signal("STOP");
    }
    let stopped = now_millis();
    let lease = cluster.register_text(lease_key).expect("the owner's lease");
    let expires = number(&lease, "expires_at_millis").expect("an expiry");
    let runs_out = expires.saturating_sub(SKEW_MS).saturating_sub(stopped);
    let zone_runs_out = ["p2", "p3"]
        .iter()
        .filter(|_| whole_zone)
        .map(|id| {
            let lease = cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .expect("a zone-mate's lease");
            let expires = number(&lease, "expires_at_millis").expect("an expiry");
            expires.saturating_sub(SKEW_MS).saturating_sub(stopped)
        })
        .max()
        .unwrap_or(0);
    // The zone slot is waited for only where a zone verdict is expected.
    let wants_zone = zone && whole_zone;
    let verdicts_key = "cluster/members/members-verdicts";

    let (mut resumed, mut refused) = (None, 0u32);
    let mut sent = acked.len();
    let started = Instant::now();
    let done = AtomicBool::new(false);
    let (revoked, zone_slot) = std::thread::scope(|scope| {
        // The lease and the verdict register are watched on a thread of
        // their own: a write to the stopped owner can wait out the
        // forward's timeout. The owner and the zone slot are judged by
        // different watchers, each on its own round, so neither waits for
        // the other.
        let watcher = scope.spawn(|| {
            let (mut revoked, mut zone_at) = (None, None);
            while !done.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(150) {
                let at = now_millis().saturating_sub(stopped);
                if revoked.is_none()
                    && cluster
                        .register_text(lease_key)
                        .is_some_and(|l| l.contains("\"revoked\":true"))
                {
                    revoked = Some(at);
                }
                if wants_zone
                    && zone_at.is_none()
                    && cluster
                        .register_text(verdicts_key)
                        .is_some_and(|v| v.contains("zone#c"))
                {
                    zone_at = Some(at);
                }
                if revoked.is_some() && (zone_at.is_some() || !wants_zone) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            (revoked, zone_at)
        });
        while resumed.is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(150),
                "no write acknowledged 150 s after the stop"
            );
            let id = format!("d{sent}");
            sent = sent.saturating_add(1);
            // A write forwarded to the stopped owner may get no answer
            // before the read times out: that is a refusal too.
            let body = doc(&id);
            let to = cluster.node(s0).addr();
            let reply =
                suite_rig::support::try_request(to, "POST", "/_bulk", Some(body.as_bytes()));
            if reply.as_ref().is_some_and(created) {
                resumed = Some(now_millis().saturating_sub(stopped));
                acked.insert(id);
            } else {
                refused = refused.saturating_add(1);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        // A verdict is waited for where one is expected (the zone verdict,
        // or `verdict` on one host); with none, a lease that ran out is
        // marked only when it is reaped, which is not waited for.
        if mode == "off" || (whole_zone && !zone) {
            done.store(true, Ordering::Release);
        }
        let seen = watcher.join().expect("the watcher");
        done.store(true, Ordering::Release);
        seen
    });
    let verdicts = cluster.register_text(verdicts_key).unwrap_or_default();
    let counted_verdicts = survivors
        .iter()
        .map(|&s| {
            let text = cluster
                .call(s, "GET", "/_nodes/_local/stats/serverless_cost", None)
                .text();
            let (_, heartbeat) = text.split_once("\"heartbeat\":").expect("heartbeat counts");
            number(heartbeat, "verdicts").expect("a verdict count")
        })
        .sum();

    owner.signal("CONT");
    for other in stopping {
        other.signal("CONT");
    }
    // Each write sent is one id: the count is at least what was
    // acknowledged and at most what was sent, and an acknowledged write
    // applied twice would show as a second version of its document.
    let last = format!("d{sent}");
    wait_for("a write after the resume", 60, || {
        created(&cluster.call(s0, "POST", "/_bulk?refresh=true", Some(&doc(&last))))
    });
    let sent = sent.saturating_add(1);
    acked.insert(last);
    let mut counted = 0u64;
    wait_for("every acknowledged write is counted", 30, || {
        let r = cluster.call(
            s0,
            "POST",
            "/logs/_search",
            Some(r#"{"query":{"match_all":{}},"size":0,"track_total_hits":true}"#),
        );
        counted = number(&r.text(), "value").unwrap_or(0);
        counted >= u64::try_from(acked.len()).expect("fits")
    });
    assert!(
        counted <= u64::try_from(sent).expect("fits"),
        "counted {counted} of {sent} sent"
    );
    for id in &acked {
        let r = cluster.call(s0, "GET", &format!("/logs/_doc/{id}"), None);
        assert_eq!(
            number(&r.text(), "_version"),
            Some(1),
            "{id} applied once: {}",
            r.text()
        );
    }
    Seen {
        runs_out,
        revoked,
        resumed: resumed.expect("resumed"),
        zone_slot,
        zone_named_at_end: verdicts.contains("zone#c"),
        zone_runs_out,
        counted_verdicts,
        refused,
    }
}

#[test]
fn a_stopped_zone_is_revoked_by_its_verdict_before_its_lease_runs_out() {
    let seen = run("verdict", true, true);
    eprintln!("verdict + zone_verdict: {seen:?}");
    let revoked = seen.revoked.expect("the owner's lease is revoked");
    assert!(
        revoked < seen.runs_out,
        "revoked {revoked} ms after the stop, its lease ran out at {} ms",
        seen.runs_out
    );
    // The ring over these fixed ids makes p3 one of the owner's watchers:
    // the owner's sample holds one silent zone-mate, and p3, pinged as
    // evidence of its zone, makes the second, so the owner's own verdict
    // can judge zone c lost. p3's watchers may take the slot first, on
    // their own round; either way it is taken before the zone's leases run
    // out, and the register is watched for it rather than read once.
    let zone_at = seen
        .zone_slot
        .unwrap_or_else(|| panic!("the verdict took the zone's slot: {seen:?}"));
    assert!(
        zone_at < seen.zone_runs_out,
        "the zone's slot was taken {zone_at} ms after the stop, its leases ran out by {} ms",
        seen.zone_runs_out
    );
    assert!(
        seen.counted_verdicts >= 1,
        "the survivor that took it counts it in its node stats"
    );
    // A forward to the stopped owner gives up once this node's view says
    // its process is gone (docs/specs/zone-loss-takeover Z5), instead of
    // waiting out the 30 s forward timeout.
    assert!(
        seen.resumed < seen.runs_out.saturating_add(2 * SKEW_MS + 5_000),
        "writes resumed {} ms after the stop, the lease ran out at {} ms",
        seen.resumed,
        seen.runs_out
    );
}

#[test]
#[ignore = "measurement: nine booted runs of about two minutes each"]
fn measure_a_stopped_zone_by_heartbeat_mode() {
    for round in 1..=3 {
        for (mode, zone) in [("off", false), ("verdict", false), ("verdict", true)] {
            let seen = run(mode, zone, true);
            eprintln!("MEASURE round={round} mode={mode} zone_verdict={zone}: {seen:?}");
        }
    }
}

/// docs/specs/zone-loss-takeover Z10: one host stopped, the rest of its
/// zone running. With `verdict` the owner's lease is revoked once it missed
/// two renewals (the lease witness), before it would run out; with the
/// heartbeat off it only runs out.
#[test]
#[ignore = "measurement: six booted runs of about two minutes each"]
fn measure_one_stopped_host_by_heartbeat_mode() {
    for round in 1..=3 {
        for mode in ["off", "verdict"] {
            let seen = run(mode, false, false);
            eprintln!("MEASURE one host round={round} mode={mode}: {seen:?}");
            if mode == "verdict" {
                let revoked = seen.revoked.expect("the owner's lease is revoked");
                assert!(revoked < seen.runs_out, "{seen:?}");
                assert!(
                    seen.zone_slot.is_none() && !seen.zone_named_at_end,
                    "one host takes no zone slot"
                );
            }
        }
    }
}
