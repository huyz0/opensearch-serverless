//! Reading one index out of Java's cluster state answer.

use super::*;

/// A hand-written answer in the shape of Java 3.10's to
/// `GET /_cluster/state/metadata,blocks/logs?flat_settings=true` for a
/// write-blocked hybrid index of two shards (unfiltered: the filtered
/// answer is the same less the other members).
const LOGS: &str = r#"{"cluster_name":"rig","cluster_uuid":"c",
"metadata":{"cluster_uuid":"c","cluster_uuid_committed":true,"templates":{},
"indices":{"logs":{"version":7,"mapping_version":1,"settings_version":3,"aliases_version":1,
"routing_num_shards":1024,"state":"open",
"settings":{"index.creation_date":"1766800000000","index.number_of_replicas":"0",
"index.number_of_shards":"2","index.provided_name":"logs","index.uuid":"Uu1",
"index.version.created":"137247827","index.refresh_interval":"5s",
"index.routing.allocation.require.oss_storage_hybrid":"true",
"index.blocks.write":"true"},
"mappings":{"_doc":{"properties":{"a":{"type":"keyword"}}}},
"aliases":[],"primary_terms":{"0":1,"1":1},"in_sync_allocations":{"0":["x"],"1":["y"]},
"rollover_info":{},"system":false}},"index-graveyard":{"tombstones":[]}},
"blocks":{"indices":{"logs":{"8":{"description":"index write (api)","retryable":false,"levels":["write"]}}}}}"#;

#[test]
fn an_index_is_read_with_its_counts_mapping_settings_and_write_block() {
    let java = read("logs", LOGS.as_bytes()).expect("reads").expect("held");
    assert_eq!(java.uuid, "Uu1");
    assert!(java.open);
    assert_eq!((java.shards, java.routing_shards), (2, 1024));
    assert_eq!(java.versions, [1, 3, 1]);
    assert_eq!(
        java.mapping.as_deref(),
        Some(r#"{"properties":{"a":{"type":"keyword"}}}"#)
    );
    assert_eq!(java.setting("index.refresh_interval"), Some("5s"));
    assert!(java.aliases.is_empty());
    assert!(java.write_block);
}

#[test]
fn a_write_block_is_the_applied_block_not_the_setting() {
    let unapplied = LOGS.replace(r#""8":{"description""#, r#""9":{"description""#);
    let java = read("logs", unapplied.as_bytes()).unwrap().unwrap();
    assert!(!java.write_block, "block 9 is not the write block");
    let other = LOGS.replace(
        r#""blocks":{"indices":{"logs""#,
        r#""blocks":{"indices":{"other""#,
    );
    let java = read("logs", other.as_bytes()).unwrap().unwrap();
    assert!(!java.write_block, "another index's block");
    let verifying = LOGS.replace(
        r#""8":{"description""#,
        r#""8":{"uuid":"tmp","description""#,
    );
    let java = read("logs", verifying.as_bytes()).unwrap().unwrap();
    assert!(
        !java.write_block,
        "a block still being verified carries a uuid"
    );
}

#[test]
fn nested_settings_aliases_and_a_closed_index_are_read() {
    let nested = r#"{"metadata":{"indices":{"logs":{"state":"close","routing_num_shards":1,
"settings":{"index":{"uuid":"U","number_of_shards":"1","refresh_interval":"1s",
"sort":{"field":["a","b"]},"hidden":true,"x":null}},
"mappings":{},"aliases":["first","second"]}}}}"#;
    let java = read("logs", nested.as_bytes()).unwrap().unwrap();
    assert_eq!(java.uuid, "U");
    assert!(!java.open);
    assert_eq!((java.shards, java.routing_shards), (1, 1));
    assert_eq!(java.mapping, None);
    assert_eq!(java.setting("index.refresh_interval"), Some("1s"));
    assert_eq!(java.setting("index.sort.field"), Some(r#"["a","b"]"#));
    assert_eq!(java.setting("index.hidden"), Some("true"));
    assert_eq!(java.setting("index.x"), None);
    assert_eq!(java.aliases, ["first", "second"]);
    let named = nested.replace(r#"["first","second"]"#, r#"{"only":{}}"#);
    assert_eq!(
        read("logs", named.as_bytes()).unwrap().unwrap().aliases,
        ["only"]
    );
}

#[test]
fn an_absent_index_is_none_and_a_broken_one_is_refused() {
    assert_eq!(read("other", LOGS.as_bytes()).unwrap(), None);
    assert_eq!(
        read("logs", br#"{"metadata":{"indices":{}}}"#).unwrap(),
        None
    );
    assert!(read("logs", b"not json").is_err());
    let no_uuid = LOGS.replace(r#""index.uuid":"Uu1","#, "");
    assert!(
        read("logs", no_uuid.as_bytes())
            .unwrap_err()
            .contains("uuid")
    );
    let no_shards = LOGS.replace(r#""index.number_of_shards":"2","#, "");
    assert!(
        read("logs", no_shards.as_bytes())
            .unwrap_err()
            .contains("shard count")
    );
    let zero = LOGS.replace(
        r#""index.number_of_shards":"2""#,
        r#""index.number_of_shards":"0""#,
    );
    assert!(
        read("logs", zero.as_bytes()).is_err(),
        "no index has no shard"
    );
    let no_routing = LOGS.replace(r#""routing_num_shards":1024,"#, "");
    let refused = read("logs", no_routing.as_bytes()).unwrap_err();
    assert!(refused.contains("routing count"), "{refused}");
    let one = no_routing.replace(
        r#""index.number_of_shards":"2""#,
        r#""index.number_of_shards":"1""#,
    );
    assert_eq!(
        read("logs", one.as_bytes())
            .unwrap()
            .unwrap()
            .routing_shards,
        1
    );
    let versionless = LOGS.replace(r#""mapping_version":1,"#, "");
    assert_eq!(
        read("logs", versionless.as_bytes())
            .unwrap()
            .unwrap()
            .versions[0],
        -1
    );
}

#[test]
fn a_name_is_escaped_into_a_path_segment() {
    use super::super::super::names::push_name;
    let mut url = String::new();
    push_name(&mut url, "a-b_c.d+e/f g");
    assert_eq!(url, "a-b_c.d+e%2Ff%20g");
}

/// Serves `answers` in order, one a connection, recording each request head.
fn stock(answers: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let served = std::thread::spawn(move || {
        let mut heads = Vec::new();
        for (status, body) in answers {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("line");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                head.push_str(&line);
            }
            heads.push(head);
            let answer = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(answer.as_bytes()).expect("answer");
        }
        heads
    });
    (origin, served)
}

#[test]
fn a_look_asks_for_one_index_with_the_callers_credentials() {
    let (origin, served) = stock(vec![
        (200, LOGS.to_owned()),
        (404, r#"{"error":{}}"#.to_owned()),
        (403, r#"{"error":{}}"#.to_owned()),
    ]);
    let agent = crate::plugin_proxy::relay::agent(
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5),
    );
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 64 << 20)
            .expect("pool"),
    );
    let java = look(&agent, &origin, "logs", Some("Basic abc"), &budget)
        .expect("looked")
        .expect("held");
    assert_eq!(java.uuid, "Uu1");
    assert_eq!(
        look(&agent, &origin, "gone", None, &budget).expect("looked"),
        None
    );
    let refused = look(&agent, &origin, "logs", None, &budget).expect_err("403");
    assert!(refused.contains("403"), "{refused}");
    let heads = served.join().expect("served");
    assert!(
        heads[0]
            .starts_with("GET /_cluster/state/metadata,blocks/logs?flat_settings=true&filter_path=metadata.indices.logs,blocks.indices.logs HTTP/1.1"),
        "{}",
        heads[0]
    );
    assert!(
        heads[0]
            .to_ascii_lowercase()
            .contains("authorization: basic abc")
    );
    assert!(!heads[1].to_ascii_lowercase().contains("authorization"));
    let gone = look(&agent, "http://127.0.0.1:1", "logs", None, &budget).expect_err("unreachable");
    assert!(gone.contains("[logs]"), "{gone}");
    let small = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(1 << 20)
            .with_pool(oss_mem::Pool::RequestBodies, 1 << 20)
            .expect("pool"),
    );
    let full = look(&agent, "http://127.0.0.1:1", "logs", None, &small).expect_err("pool");
    assert!(full.contains("cannot be read now"), "{full}");
}
