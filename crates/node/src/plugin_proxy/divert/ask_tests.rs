//! Reading Java's answer to whether it holds a name, in the shapes Java
//! 3.10 answers `GET /<name>/_settings/index.default_pipeline` with
//! `include_defaults=true`.

use super::default_pipeline;
use crate::plugin_proxy::divert::holds::Says;

#[test]
fn an_index_with_a_default_pipeline_reroutes_and_none_holds() {
    assert_eq!(
        default_pipeline(
            br#"{"plain":{"settings":{},"defaults":{"index.default_pipeline":"_none"}}}"#
        ),
        Says::Holds,
        "no default pipeline set"
    );
    assert_eq!(
        default_pipeline(
            br#"{"none":{"settings":{"index.default_pipeline":"_none"},"defaults":{}}}"#
        ),
        Says::Holds,
        "_none set is no pipeline"
    );
    assert_eq!(
        default_pipeline(
            br#"{"a":{"settings":{},"defaults":{"index.default_pipeline":"_none"}},
                 ".ds-logs-000001":{"settings":{"index.default_pipeline":"by-date"},"defaults":{}}}"#
        ),
        Says::Reroutes("by-date".into()),
        "one index of an alias or a data stream's backing index is enough"
    );
}

#[test]
fn an_answer_that_cannot_rule_a_pipeline_out_is_unsure() {
    for body in [
        &b""[..],
        b"[]",
        b"{}",
        b"{\"logs\":{}}",
        b"{\"logs\":{\"settings\":{}}}",
        b"{\"logs\":{\"settings\":{\"index.default_pipeline\":1}}}",
        b"{\"logs\":",
    ] {
        assert_eq!(
            default_pipeline(body),
            Says::Unsure,
            "{}",
            String::from_utf8_lossy(body)
        );
    }
}

/// A stock cluster stand-in answering `count` questions over plain HTTP:
/// each request's head, lowercased.
fn stand_in(count: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let handle = std::thread::spawn(move || {
        let mut heads = Vec::new();
        for _ in 0..count {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(socket.try_clone().expect("clone"));
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line.to_ascii_lowercase());
            }
            let reply = "HTTP/1.1 404 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            socket.write_all(reply.as_bytes()).expect("reply");
            heads.push(head);
        }
        heads
    });
    (origin, handle)
}

struct Origin(String);

impl oss_types::settings::Source for Origin {
    fn value(&self, key: &str) -> Option<&str> {
        (key == "serverless.stock.upstream").then_some(self.0.as_str())
    }
}

#[test]
fn a_question_carries_the_clients_credentials_or_the_route_nodes_never_both() {
    use std::sync::Arc;
    use std::time::Duration;

    use super::{Ask, SettingsOfName};
    use crate::plugin_proxy::divert::holds::Asker;
    use crate::plugin_proxy::divert::identity::Identity;

    let basic = std::env::temp_dir().join(format!("oss-ask-basic-{}", std::process::id()));
    std::fs::write(&basic, "route:s3cret\n").expect("basic");
    let identity = Identity::load(&crate::assemble::StockIdentityFiles {
        basic: Some(basic.clone()),
        ..Default::default()
    })
    .expect("identity");
    let _ = std::fs::remove_file(&basic);
    let (origin, handle) = stand_in(4);
    let upstream = Arc::new(super::Upstream::default());
    upstream.apply(&Origin(origin));
    let wait = Duration::from_secs(5);
    let ask = SettingsOfName {
        upstream,
        agent: identity.agent(wait, wait),
        own: identity.own(wait, wait),
    };
    assert_eq!(ask.ask("a", Asker::Client(Some("Basic dTpw"))), Says::Lacks);
    assert_eq!(ask.ask("b", Asker::Client(None)), Says::Lacks);
    assert_eq!(ask.ask("c", Asker::Route), Says::Lacks);
    assert_eq!(ask.secured(), None, "a 404 does not say");
    let heads = handle.join().expect("served");
    let route = "authorization: basic cm91dgu6cznjcmv0";
    assert!(
        heads[0].contains("authorization: basic dtpw"),
        "{}",
        heads[0]
    );
    assert!(!heads[0].contains(route), "{}", heads[0]);
    assert!(!heads[1].contains("authorization"), "{}", heads[1]);
    assert!(heads[2].starts_with("get /c/_settings"), "{}", heads[2]);
    assert!(
        heads[2].contains(route),
        "a create's question: {}",
        heads[2]
    );
    assert!(
        heads[3].starts_with("get /_nodes/_local/plugins"),
        "{}",
        heads[3]
    );
    assert!(
        heads[3].contains(route),
        "the look at Java's plugins: {}",
        heads[3]
    );
}

// docs/specs/unlisted-indices AC-38
#[test]
fn the_cluster_uuid_is_read_from_the_root_answer() {
    use super::cluster_uuid_of;
    let body =
        br#"{"name":"n1","cluster_name":"c","cluster_uuid":"Ab_Cd","version":{"number":"3.1.0"}}"#;
    assert_eq!(cluster_uuid_of(body).as_deref(), Some("Ab_Cd"));
    assert_eq!(cluster_uuid_of(br#"{"cluster_uuid":""}"#), None);
    assert_eq!(cluster_uuid_of(br#"{"cluster_uuid":7}"#), None);
    assert_eq!(cluster_uuid_of(b"not json"), None);
}
