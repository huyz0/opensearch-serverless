//! docs/specs/replication AC-13 and AC-16: what `_start`, `_status`, `_stop`
//! and a follower's gets cost the follower's store, on the S3 emulator, from
//! the cost header.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::{Credentials, Emulator};
use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

use crate::replication_follow::{call, leader, wait_status};

/// A follower deployment on the S3 emulator that may read remote `east`
/// at `leader`.
fn follower_on_s3(leader: &std::path::Path) -> (S3Server, Node) {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 28, 11)),
        "replcost",
        "us-east-1",
        Credentials::new("replaccess", "replsecret"),
    )
    .expect("the S3 front end");
    let endpoint = server.endpoint();
    let roots = leader.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint.as_str(),
                "OSS_S3_BUCKET" => "replcost",
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "replaccess",
                "OSS_S3_SECRET_KEY" => "replsecret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_STORE_USAGE" => "true",
                "OSS_REPLICATION_REMOTE_ROOTS" => roots.as_str(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    let node = start(&config).expect("starts");
    let body = format!(
        r#"{{"persistent":{{"cluster.remote.east.store.type":"fs","cluster.remote.east.store.root":"{roots}"}}}}"#
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    (server, node)
}

/// The store requests of `method target` with `body`, by kind, from the
/// cost header, and the status.
fn cost(node: &Node, method: &str, target: &str, body: &str) -> (u16, Vec<(String, u64)>) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(node.addr()).expect("connects");
    let head = format!(
        "{method} {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\n\
         x-opensearch-serverless-cost: report\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("sends");
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text[9..12].parse().expect("a status");
    let value = text
        .lines()
        .find_map(|l| l.strip_prefix("x-opensearch-serverless-cost: "))
        .unwrap_or_else(|| panic!("a cost header: {text}"));
    let counts = value
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .filter_map(|(k, v)| Some((k.to_owned(), v.parse().ok()?)))
        .collect();
    (status, counts)
}

fn of(counts: &[(String, u64)], kinds: &[&str]) -> u64 {
    counts
        .iter()
        .filter(|(k, _)| kinds.contains(&k.as_str()))
        .map(|(_, n)| n)
        .sum()
}

const READS: &[&str] = &["get", "get_range", "head"];
const WRITES: &[&str] = &["put", "copy"];
const LISTS: &[&str] = &["list"];

#[test]
fn start_status_pause_resume_and_stop_cost_their_rows_and_list_nothing() {
    let leader_root = TempDir::new("repl-cost-leader");
    leader(leader_root.path());
    let (_server, node) = follower_on_s3(leader_root.path());
    let body = r#"{"leader_alias":"east","leader_index":"logs"}"#;
    let (status, start) = cost(&node, "PUT", "/_plugins/_replication/copy/_start", body);
    assert_eq!(status, 200, "{start:?}");
    let detail = "a start of a two-shard follow";
    let check = oss_testkit::budget::check;
    check("replication.start.gets", of(&start, READS), detail);
    check("replication.start.puts", of(&start, WRITES), detail);
    check("replication.start.lists", of(&start, LISTS), detail);
    wait_status(&node, "copy", "SYNCING");
    let (status, read) = cost(&node, "GET", "/_plugins/_replication/copy/_status", "");
    assert_eq!(status, 200);
    let detail = "a status of a running follow";
    check("replication.status.gets", of(&read, READS), detail);
    check("replication.status.puts", of(&read, WRITES), detail);
    check("replication.status.lists", of(&read, LISTS), detail);
    let (status, pause) = cost(&node, "POST", "/_plugins/_replication/copy/_pause", "");
    assert_eq!(status, 200, "{pause:?}");
    let detail = "a pause of a syncing follow";
    check("replication.pause.gets", of(&pause, READS), detail);
    check("replication.pause.puts", of(&pause, WRITES), detail);
    check("replication.pause.lists", of(&pause, LISTS), detail);
    let (status, resume) = cost(&node, "POST", "/_plugins/_replication/copy/_resume", "");
    assert_eq!(status, 200, "{resume:?}");
    let detail = "a resume of a paused follow";
    check("replication.resume.gets", of(&resume, READS), detail);
    check("replication.resume.puts", of(&resume, WRITES), detail);
    check("replication.resume.lists", of(&resume, LISTS), detail);
    let (status, stop) = cost(&node, "POST", "/_plugins/_replication/copy/_stop", "");
    assert_eq!(status, 200, "{stop:?}");
    let detail = "a stop of a two-shard follow";
    check("replication.stop.gets", of(&stop, READS), detail);
    check("replication.stop.puts", of(&stop, WRITES), detail);
    check("replication.stop.lists", of(&stop, LISTS), detail);
}

#[test]
fn a_follower_s_gets_cost_their_rows_and_list_nothing() {
    let leader_root = TempDir::new("repl-cost-get-leader");
    leader(leader_root.path());
    let (_server, node) = follower_on_s3(leader_root.path());
    let body = r#"{"leader_alias":"east","leader_index":"logs"}"#;
    let (status, _) = cost(&node, "PUT", "/_plugins/_replication/copy/_start", body);
    assert_eq!(status, 200);
    wait_status(&node, "copy", "SYNCING");
    let check = oss_testkit::budget::check;
    // The first get opens the shard as a search opens it.
    let (status, first) = cost(&node, "GET", "/copy/_doc/d3", "");
    assert_eq!(status, 200, "{first:?}");
    let detail = "a follower's first get, opening its shard";
    check("replication.get.first.gets", of(&first, READS), detail);
    check("replication.get.first.puts", of(&first, WRITES), detail);
    check("replication.get.first.lists", of(&first, LISTS), detail);
    let (status, again) = cost(&node, "GET", "/copy/_doc/d4", "");
    assert_eq!(status, 200, "{again:?}");
    let (status, mget) = cost(&node, "POST", "/copy/_mget", r#"{"ids":["d1","d2"]}"#);
    assert_eq!(status, 200, "{mget:?}");
    let detail = "a follower's get and two-id mget on an open shard";
    let both: Vec<_> = again.iter().chain(&mget).cloned().collect();
    check("replication.get.open.gets", of(&both, READS), detail);
    check("replication.get.open.puts", of(&both, WRITES), detail);
    check("replication.get.open.lists", of(&both, LISTS), detail);
}
