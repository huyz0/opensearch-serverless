//! docs/specs/zone-loss-takeover/SPEC.md Z33: a booted partition. Nine node
//! processes in three zones, 60 s leases, the heartbeat at its defaults;
//! zone `c` is cut from `a` and `b` on the transport, both ways, while every
//! node still reaches the store. Nobody may be judged dead: no verdict, no
//! revoked lease, every lease renewed through the cut; once it heals every
//! node's writes are acknowledged again.
//!
//! The cut is iptables over a cgroup of zone `c`'s processes, so the test
//! needs root, iptables with the cgroup match and cgroup v2: it is ignored
//! and run by hand, `cargo test -p oss-node --all-features --test
//! heartbeat_partition_procs -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod load_rig;
#[path = "proc_rig/fleet.rs"]
mod proc_fleet;
mod proc_rig;
mod suite_rig;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use load_rig::INDEX;
use oss_format::NodeLease;
use proc_fleet::{STEPS, TTL_MS, heartbeat_counts, number, put_mode, wait_mode};
use proc_rig::{Proc, spawn_in};
use suite_rig::{Cluster, wait_for};

const ZONES: [&str; 3] = ["a", "b", "c"];

/// How long the cut holds: one and a half lease lifetimes.
const CUT: Duration = Duration::from_millis(TTL_MS * 3 / 2);

/// A cgroup of its own under the cgroup v2 root, removed when dropped.
struct Group {
    dir: PathBuf,
    /// Its path relative to the cgroup v2 root, as iptables names it.
    name: String,
}

impl Group {
    fn new() -> Self {
        let root = PathBuf::from("/sys/fs/cgroup/unified");
        let root = if root.join("cgroup.procs").exists() {
            root
        } else {
            PathBuf::from("/sys/fs/cgroup")
        };
        let name = format!("oss-partition-{}", std::process::id());
        let dir = root.join(&name);
        std::fs::create_dir(&dir).expect("a cgroup v2 directory (run as root)");
        Self { dir, name }
    }

    fn procs(&self) -> PathBuf {
        self.dir.join("cgroup.procs")
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.dir);
    }
}

/// iptables rules dropping transport traffic between a cgroup and everyone
/// else; deleted when dropped, whatever happened.
struct Cut {
    comment: String,
}

fn iptables(args: &[&str]) -> std::process::Output {
    Command::new("iptables")
        .args(args)
        .output()
        .expect("iptables runs")
}

impl Cut {
    fn new(group: &Group, inside: &[u16], outside: &[u16]) -> Self {
        // Rules a killed earlier run left behind would still cut its ports.
        drop(Self {
            comment: "oss-partition-".to_owned(),
        });
        let cut = Self {
            comment: format!("oss-partition-{}", std::process::id()),
        };
        let ports = |p: &[u16]| p.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
        let (inside, outside) = (ports(inside), ports(outside));
        for (negate, dports) in [(false, &outside), (true, &inside)] {
            let mut args = vec!["-I", "OUTPUT", "1", "-o", "lo", "-p", "tcp", "-m", "cgroup"];
            if negate {
                args.push("!");
            }
            args.extend([
                "--path",
                group.name.as_str(),
                "-m",
                "multiport",
                "--dports",
                dports.as_str(),
                "-m",
                "comment",
                "--comment",
                cut.comment.as_str(),
                "-j",
                "DROP",
            ]);
            let out = iptables(&args);
            assert!(
                out.status.success(),
                "iptables refused the rule: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        cut
    }
}

impl Drop for Cut {
    fn drop(&mut self) {
        let listed = iptables(&["-S", "OUTPUT"]);
        let rules = String::from_utf8_lossy(&listed.stdout).into_owned();
        for rule in rules.lines().filter(|r| r.contains(&self.comment)) {
            let Some(spec) = rule.strip_prefix("-A ") else {
                continue;
            };
            let mut args = vec!["-D"];
            args.extend(spec.split_whitespace().map(|w| w.trim_matches('"')));
            let _ = iptables(&args);
        }
    }
}

fn lease(cluster: &Cluster, id: &str) -> NodeLease {
    let text = cluster
        .register_text(&format!("cluster/members/lease-{id}"))
        .expect("a lease");
    NodeLease::parse(text.as_bytes()).expect("parses")
}

/// Writes 24 documents of distinct ids through `node`, one bulk: whether
/// every one was acknowledged.
fn writes_everywhere(node: &Proc, round: u64) -> bool {
    let body: String = (0..24)
        .map(|i| format!("{{\"index\":{{\"_id\":\"h{round}-{i}\"}}}}\n{{\"n\":{i}}}\n"))
        .collect();
    let reply = node.call("POST", "/load/_bulk", Some(&body));
    reply.status == 200 && reply.text().contains("\"errors\":false")
}

#[test]
#[ignore = "needs root, iptables with the cgroup match and cgroup v2; about two minutes"]
fn a_zone_cut_off_from_the_others_but_not_from_the_store_loses_no_lease() {
    let cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    put_mode(&cluster, true);
    let group = Group::new();
    let ids: Vec<String> = (0..9).map(|i| format!("p{i}")).collect();
    let nodes: Vec<Proc> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            let zone = ZONES[i % 3];
            let procs = group.procs();
            spawn_in(&cluster, id, zone, (zone == "c").then_some(procs.as_path()))
        })
        .collect();
    wait_for("every node sees the fleet", 90, || {
        nodes.iter().all(|n| {
            number(
                &n.call("GET", "/_cluster/health", None).text(),
                "number_of_nodes",
            ) == Some(9)
        })
    });
    let made = nodes[0].call("PUT", "/load", Some(INDEX));
    assert_eq!(made.status, 200, "{}", made.text());
    wait_mode(&cluster, &ids, true);
    for (round, node) in nodes.iter().enumerate() {
        assert!(writes_everywhere(node, round as u64), "before the cut");
    }
    let before: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
    let renewed_before: Vec<i64> = ids
        .iter()
        .map(|id| lease(&cluster, id).renewed_at_millis(TTL_MS as i64))
        .collect();
    let inside: Vec<u16> = nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 == 2)
        .map(|(_, n)| n.transport)
        .collect();
    let outside: Vec<u16> = nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 != 2)
        .map(|(_, n)| n.transport)
        .collect();

    // Single writes round the nodes through the cut, counted, not asserted:
    // a shard owned across the cut cannot be written while its owner stands.
    let stop = Arc::new(AtomicBool::new(false));
    let (acked, refused) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let https: Vec<std::net::SocketAddr> = nodes.iter().map(|n| n.http).collect();
    let writing = {
        let (stop, acked, refused) = (Arc::clone(&stop), Arc::clone(&acked), Arc::clone(&refused));
        std::thread::spawn(move || {
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let at = https[(i % 9) as usize];
                let body = format!("{{\"n\":{i}}}");
                let reply = suite_rig::request(
                    at,
                    "PUT",
                    &format!("/load/_doc/w{i}"),
                    Some(body.as_bytes()),
                );
                let count = if matches!(reply.status, 200 | 201) {
                    &acked
                } else {
                    &refused
                };
                count.fetch_add(1, Ordering::Relaxed);
                i += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };

    let cut = Cut::new(&group, &inside, &outside);
    let began = Instant::now();
    std::thread::sleep(CUT);
    let during: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
    let leases: Vec<NodeLease> = ids.iter().map(|id| lease(&cluster, id)).collect();
    drop(cut);
    let healed = Instant::now();
    println!(
        "cut held {:.1}s; writes during it: {} acknowledged, {} refused",
        began.elapsed().as_secs_f64(),
        acked.load(Ordering::Relaxed),
        refused.load(Ordering::Relaxed)
    );
    for (id, counts) in ids.iter().zip(&during) {
        let shown: Vec<String> = STEPS
            .iter()
            .zip(counts)
            .map(|(s, c)| format!("{s} {c}"))
            .collect();
        println!("  {id}: {}", shown.join(", "));
    }
    // Both sides suspected someone: the cut took both ways.
    let rose =
        |side: usize| (0..9).any(|i| (i % 3 == 2) == (side == 1) && during[i][0] > before[i][0]);
    assert!(
        rose(0),
        "no node of a or b suspected anyone: the cut did not take"
    );
    assert!(
        rose(1),
        "no node of c suspected anyone: the cut did not take that way"
    );
    let checks: u64 = during.iter().zip(&before).map(|(d, b)| d[2] - b[2]).sum();
    assert!(checks > 0, "no suspect reached a store check");
    for (id, counts) in ids.iter().zip(&during) {
        assert_eq!(counts[4], 0, "{id} took a verdict");
    }
    for ((id, lease), before) in ids.iter().zip(&leases).zip(&renewed_before) {
        assert!(!lease.revoked, "{id}'s lease was revoked");
        assert!(
            lease.renewed_at_millis(TTL_MS as i64) > *before,
            "{id}'s lease was not renewed during the cut"
        );
    }

    let mut round = 100u64;
    let back = (|| {
        let deadline = healed + Duration::from_millis(TTL_MS);
        let mut waiting: Vec<&Proc> = nodes.iter().collect();
        while Instant::now() < deadline {
            waiting.retain(|n| {
                round += 1;
                !writes_everywhere(n, round)
            });
            if waiting.is_empty() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        false
    })();
    stop.store(true, Ordering::Relaxed);
    writing.join().expect("the writer thread");
    println!(
        "every node writes again {:.1}s after the heal",
        healed.elapsed().as_secs_f64()
    );
    assert!(
        back,
        "a node's writes were refused a lease lifetime after the heal"
    );
    for id in &ids {
        assert!(
            !lease(&cluster, id).revoked,
            "{id}'s lease was revoked after the heal"
        );
    }
    drop(nodes);
    drop(group);
}
