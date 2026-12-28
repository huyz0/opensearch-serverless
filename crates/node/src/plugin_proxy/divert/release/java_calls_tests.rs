//! Tests of the release's calls to the stock cluster against a scripted
//! server. A test file under `#[cfg(test)]`.

use std::io::{BufRead, BufReader, Read, Write};
use std::time::Duration;

use oss_doc::mapping::json::parse;

use super::{JavaHttp, managed, primaries_of, snapshotting};
use crate::plugin_proxy::divert::release::runner::{Java, Primary};

/// Serves `answers` in order, one a connection, recording each request's
/// head and body.
pub(crate) fn stock(
    answers: Vec<(u16, &'static str)>,
) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let served = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, body) in answers {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut head = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("line");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = n.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
            }
            let mut sent = vec![0; length];
            reader.read_exact(&mut sent).expect("body");
            head.push_str(&String::from_utf8_lossy(&sent));
            seen.push(head);
            let answer = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(answer.as_bytes()).expect("answer");
        }
        seen
    });
    (origin, served)
}

pub(crate) fn budget() -> oss_mem::MemoryBudget {
    oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 64 << 20)
            .expect("pool"),
    )
}

pub(crate) fn agent() -> ureq::Agent {
    crate::plugin_proxy::relay::agent(Duration::from_secs(5), Duration::from_secs(5))
}

pub(crate) fn java<'a>(
    agent: &'a ureq::Agent,
    origin: &'a str,
    budget: &'a oss_mem::MemoryBudget,
    secured: bool,
) -> JavaHttp<'a> {
    JavaHttp {
        agent,
        origin,
        name: "logs",
        authorization: Some("Basic abc"),
        budget,
        secured: Box::new(move || Ok(secured)),
    }
}

#[test]
fn the_mark_is_set_and_cleared_only_when_acknowledged() {
    let (origin, served) = stock(vec![
        (200, r#"{"acknowledged":true}"#),
        (200, r#"{"acknowledged":true}"#),
        (200, r#"{"acknowledged":false}"#),
        (403, r#"{"error":{}}"#),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.mark(Some("U:r9")).expect("set");
    java.mark(None).expect("cleared");
    let late = java.mark(Some("U:r9")).expect_err("not acknowledged");
    assert!(late.contains("acknowledged: true"), "{late}");
    let refused = java.mark(None).expect_err("403");
    assert!(refused.contains("403"), "{refused}");
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("PUT /logs/_settings HTTP/1.1"),
        "{}",
        seen[0]
    );
    assert!(
        seen[0]
            .to_ascii_lowercase()
            .contains("authorization: basic abc")
    );
    assert!(
        seen[0].ends_with(r#"{"index.routing.allocation.exclude.oss_release":"U:r9"}"#),
        "{}",
        seen[0]
    );
    assert!(
        seen[1].ends_with(r#"{"index.routing.allocation.exclude.oss_release":null}"#),
        "{}",
        seen[1]
    );
}

#[test]
fn the_block_needs_every_shard_and_the_index_blocked() {
    let good = r#"{"acknowledged":true,"shards_acknowledged":true,"indices":[{"name":"logs","blocked":true}]}"#;
    let (origin, served) = stock(vec![
        (200, good),
        (
            200,
            r#"{"acknowledged":true,"shards_acknowledged":false,"indices":[{"name":"logs","blocked":true}]}"#,
        ),
        (
            200,
            r#"{"acknowledged":true,"shards_acknowledged":true,"indices":[{"name":"other","blocked":true}]}"#,
        ),
        (
            200,
            r#"{"acknowledged":true,"shards_acknowledged":true,"indices":[{"name":"logs","blocked":false}]}"#,
        ),
        (200, r#"{"acknowledged":true,"shards_acknowledged":true}"#),
        (400, r#"{"error":{}}"#),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.block().expect("blocked");
    let some = java.block().expect_err("a shard did not");
    assert!(some.contains("shards_acknowledged"), "{some}");
    for _ in 0..3 {
        let why = java.block().expect_err("not this index");
        assert!(why.contains("is blocked"), "{why}");
    }
    assert!(java.block().expect_err("400").contains("400"));
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("PUT /logs/_block/write HTTP/1.1"),
        "{}",
        seen[0]
    );
}

#[test]
fn primaries_are_read_in_shard_order_and_a_missing_one_is_refused() {
    let rows = parse(
        br#"[{"shard":"1","prirep":"p","state":"STARTED","docs":"0"},
            {"shard":"0","prirep":"r","state":"STARTED","docs":"9"},
            {"shard":"0","prirep":"p","state":"STARTED","docs":"5"}]"#,
    )
    .expect("json");
    assert_eq!(
        primaries_of(&rows),
        Ok(vec![
            Primary {
                started: true,
                docs: Some(5)
            },
            Primary {
                started: true,
                docs: Some(0)
            },
        ])
    );
    let unassigned =
        parse(br#"[{"shard":"0","prirep":"p","state":"UNASSIGNED","docs":null}]"#).expect("json");
    assert_eq!(
        primaries_of(&unassigned),
        Ok(vec![Primary {
            started: false,
            docs: None
        }]),
        "an unknown count is never read as none"
    );
    for bad in [
        br#"[{"shard":"1","prirep":"p","state":"STARTED","docs":"0"}]"#.as_slice(),
        br#"[{"shard":"x","prirep":"p"}]"#,
        br#"[{"shard":"7","prirep":"p"}]"#,
        br#"{}"#,
    ] {
        let json = parse(bad).expect("json");
        assert!(
            primaries_of(&json).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }

    let (origin, served) = stock(vec![
        (
            200,
            r#"[{"shard":"0","prirep":"p","state":"STARTED","docs":"2"}]"#,
        ),
        (404, r#"{"error":{}}"#),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    assert_eq!(java.primaries().expect("read").len(), 1);
    assert!(java.primaries().expect_err("404").contains("404"));
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("GET /_cat/shards/logs?format=json&h=shard,prirep,state,docs HTTP/1.1"),
        "{}",
        seen[0]
    );
}

#[test]
fn a_policy_a_snapshot_or_the_security_plugin_refuse() {
    let unmanaged = parse(br#"{"logs":{"index.plugins.index_state_management.policy_id":null},"total_managed_indices":0}"#).expect("json");
    let managed_one = parse(br#"{"logs":{"index.plugins.index_state_management.policy_id":"p"},"total_managed_indices":1}"#).expect("json");
    assert!(!managed(&unmanaged));
    assert!(managed(&managed_one));
    assert!(managed(&parse(b"{}").expect("json")), "unknown is managed");
    let snaps = parse(br#"{"snapshots":[{"indices":{"other":{}}},{"indices":{"logs":{}}}]}"#)
        .expect("json");
    assert!(snapshotting(&snaps, "logs"));
    assert!(!snapshotting(&snaps, "metrics"));
    assert!(!snapshotting(
        &parse(br#"{"snapshots":[]}"#).expect("json"),
        "logs"
    ));
    assert!(
        snapshotting(&parse(b"{}").expect("json"), "logs"),
        "unknown is in one"
    );

    let (origin, served) = stock(vec![
        (200, r#"{"total_managed_indices":0}"#),
        (200, r#"{"snapshots":[]}"#),
        (400, r#"{"error":"no handler found"}"#),
        (200, r#"{"snapshots":[{"indices":{"logs":{}}}]}"#),
        (200, r#"{"total_managed_indices":1}"#),
        (200, r#"{"snapshots":[]}"#),
        (500, r#"{"error":{}}"#),
        (200, r#"{"total_managed_indices":0}"#),
        (503, r#"{"error":{}}"#),
    ]);
    let (agent, budget) = (agent(), budget());
    let clean = java(&agent, &origin, &budget, false);
    assert_eq!(clean.refusals(), Ok(Vec::new()));
    let snap = clean.refusals().expect("asked");
    assert_eq!(snap.len(), 1);
    assert!(snap[0].contains("snapshot"), "{snap:?}");
    let secured = java(&agent, &origin, &budget, true);
    let both = secured.refusals().expect("asked");
    assert_eq!(both.len(), 2, "{both:?}");
    assert!(both[0].contains("security plugin") && both[1].contains("policy"));
    assert!(clean.refusals().expect_err("500").contains("500"));
    assert!(clean.refusals().expect_err("503").contains("503"));
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("GET /_plugins/_ism/explain/logs HTTP/1.1"),
        "{}",
        seen[0]
    );
    assert!(
        seen[1].starts_with("GET /_snapshot/_status HTTP/1.1"),
        "{}",
        seen[1]
    );
}

#[test]
fn a_call_reserves_first_and_reads_an_empty_answer() {
    let small = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(1 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 1 << 20)
            .expect("pool"),
    );
    let agent = agent();
    let java = java(&agent, "http://127.0.0.1:1", &small, false);
    assert!(
        java.mark(None)
            .expect_err("pool")
            .contains("cannot be asked now")
    );
    let budget = budget();
    let java = super::JavaHttp {
        origin: "http://127.0.0.1:1",
        ..java_at(&agent, &budget)
    };
    assert!(
        java.block()
            .expect_err("unreachable")
            .contains("stock cluster")
    );
    let (origin, served) = stock(vec![(200, ""), (200, "not json")]);
    let java = super::JavaHttp {
        origin: &origin,
        ..java_at(&agent, &budget)
    };
    assert!(java.mark(None).expect_err("empty").contains("acknowledged"));
    assert!(java.mark(None).is_err());
    served.join().expect("served");
}

fn java_at<'a>(agent: &'a ureq::Agent, budget: &'a oss_mem::MemoryBudget) -> JavaHttp<'a> {
    java(agent, "", budget, false)
}

#[test]
fn the_block_is_lifted_only_when_acknowledged() {
    let (origin, served) = stock(vec![
        (200, r#"{"acknowledged":true}"#),
        (200, r#"{"acknowledged":false}"#),
    ]);
    let (agent, budget) = (agent(), budget());
    let java = java(&agent, &origin, &budget, false);
    java.unblock().expect("lifted");
    assert!(java.unblock().is_err());
    let seen = served.join().expect("served");
    assert!(
        seen[0].starts_with("PUT /logs/_settings HTTP/1.1"),
        "{}",
        seen[0]
    );
    assert!(
        seen[0].ends_with(r#"{"index.blocks.write":false}"#),
        "{}",
        seen[0]
    );
}
