//! docs/specs/metadata-on-state AC-43 (ADR 0908 G2c): a fleet that keeps
//! its catalog, leases and shards' registers on the state group loses the
//! zone of an `ebs` shard's writer, and with it one of the three state
//! voters, under writes: no acknowledged document is lost, writes resume
//! on the survivors once the writer's lease lapses (the takeover reads the
//! shard's head on the group), and the zone returning serves every
//! document. The bucket holds no shard head or commit register throughout.
//! Times are provisional (one sandbox, six nodes in one process).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ebs_rig::{Fleet, ebs_fleet, until};

/// The shortest lease the state group's timing allows (a renewal must fit
/// an election and a client deadline twice over).
const TTL_MILLIS: u64 = 36_000;

/// Writes documents 2, 3, ... to `addr` until `stop`, retrying an id until
/// it is acknowledged; the ids acknowledged, each with its instant.
fn write_until(addr: std::net::SocketAddr, stop: &AtomicBool) -> Vec<(u32, Instant)> {
    let mut acked = Vec::new();
    let mut id = 2u32;
    while !stop.load(Ordering::Relaxed) {
        let body = format!(r#"{{"n":{id}}}"#);
        let path = format!("/kept/_doc/{id}");
        let put = support::request(addr, "PUT", &path, Some(body.as_bytes()));
        if (200..300).contains(&put.status) {
            acked.push((id, Instant::now()));
            id += 1;
        } else {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    acked
}

/// Whether `addr` answers document 1 and every id of `ids` as found.
fn serves_all(addr: std::net::SocketAddr, ids: &[u32]) -> Result<(), String> {
    for id in std::iter::once(1).chain(ids.iter().copied()) {
        let got = support::request(addr, "GET", &format!("/kept/_doc/{id}"), None);
        if !got.text().contains(r#""found":true"#) {
            return Err(format!("{id}: {} {}", got.status, got.text()));
        }
    }
    Ok(())
}

/// Shard heads and commit registers in the bucket at `root`.
fn bucket_registers(root: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_owned();
            if path.is_dir() {
                dirs.push(path);
            } else if rel.file_name().and_then(|n| n.to_str()) == Some("manifest")
                || (rel.starts_with("shards") && !rel.starts_with("shards/templates"))
            {
                found.push(rel.display().to_string());
            }
        }
    }
    found
}

#[test]
fn a_lost_writer_zone_with_its_voter_loses_no_acknowledged_document() {
    ebs_rig::ZONES.store(3, Ordering::Relaxed);
    ebs_rig::LEASE_TTL_MILLIS.store(TTL_MILLIS, Ordering::Relaxed);
    *ebs_rig::GROUP.lock().unwrap() = (0..3).map(|_| ebs_rig::free_port()).collect();
    let mut f = ebs_fleet(6);
    let fast = br#"{"persistent":{"serverless.wal.node_log.quorum.roll_after_seconds":2}}"#;
    let first = f.nodes[0].as_ref().expect("running");
    let set = support::request(first.addr(), "PUT", "/_cluster/settings", Some(fast));
    assert_eq!(set.status, 200, "{}", set.text());
    let lost_zone = Fleet::zone(f.writer);
    let lost: Vec<usize> = (0..6).filter(|&i| Fleet::zone(i) == lost_zone).collect();
    assert!(lost.iter().any(|&i| i < 3), "a voter is in the lost zone");
    let client = (0..6)
        .find(|&i| Fleet::zone(i) != lost_zone)
        .expect("a survivor");
    let addr = f.nodes[client].as_ref().expect("running").addr();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || write_until(addr, &stop))
    };
    std::thread::sleep(Duration::from_secs(3));
    let killed = Instant::now();
    for &i in &lost {
        f.nodes[i].take().expect("running").crash();
    }
    // Writes resume once the lost writer's lease lapses and a survivor
    // takes the shard from its head on the group.
    let resumed = {
        let probe = "/kept/_doc/probe";
        let mut at = None;
        until(TTL_MILLIS / 1000 * 3, || {
            let put = support::request(addr, "PUT", probe, Some(br#"{"n":0}"#));
            if (200..300).contains(&put.status) {
                at = Some(killed.elapsed());
            }
            at.is_some()
        });
        at
    };
    std::thread::sleep(Duration::from_secs(2));
    stop.store(true, Ordering::Relaxed);
    let acked = writer.join().expect("the writer");
    let after = acked.iter().filter(|(_, t)| *t > killed).count();
    println!(
        "group zone loss: {} acknowledged, {after} after the loss, resumed after {resumed:?}",
        acked.len()
    );
    assert!(
        resumed.is_some(),
        "writes resumed within three lease lifetimes: {}",
        f.all_stats()
    );
    let ids: Vec<u32> = acked.iter().map(|(id, _)| *id).collect();
    let survivor = f.nodes[client].as_ref().expect("running").addr();
    assert!(
        until(60, || serves_all(survivor, &ids).is_ok()),
        "a survivor serves every acknowledged document: {:?}",
        serves_all(survivor, &ids)
    );
    // The zone returns and its nodes serve every document too.
    for &i in &lost {
        f.restart(i);
    }
    let back = f.nodes[lost[0]].as_ref().expect("restarted").addr();
    assert!(
        until(120, || serves_all(back, &ids).is_ok()),
        "the returned zone serves every acknowledged document: {:?}",
        serves_all(back, &ids)
    );
    assert_eq!(
        bucket_registers(&f.root),
        Vec::<String>::new(),
        "no shard head or commit register in the bucket"
    );
    ebs_rig::GROUP.lock().unwrap().clear();
}
