//! A member's answers to the nodes-level requests Java 3.10.0 wrote
//! (`crates/stock-wire/tests/fixtures/nodes.txt`).

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use oss_stock_wire::nodes::{
    HotThreadsRequest, Level, NodesInfoRequest, NodesStatsRequest, NodesUsageRequest,
};
use oss_transport::exception::ExceptionKind;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::Input;
use oss_transport::traffic::Traffic;
use oss_transport::version::WireVersion;

use super::Local;

fn row(kind: &str, desc: &str) -> Vec<u8> {
    let line = include_str!("../../../stock-wire/tests/fixtures/nodes.txt")
        .lines()
        .find(|line| line.starts_with(&format!("{kind}\t{desc}\t")))
        .unwrap_or_else(|| panic!("no row {kind} {desc}"));
    let hex = line.rsplit('\t').next().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i.saturating_add(2)).unwrap(), 16).unwrap())
        .collect()
}

fn local() -> Local {
    let node = DiscoveryNode {
        name: "rust-1".into(),
        id: "member-id".into(),
        ephemeral_id: "member-ephemeral".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 19310,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    };
    Local::new(node, "oss-stock-rig", Arc::new(Traffic::default()))
}

fn info(desc: &str) -> NodesInfoRequest {
    NodesInfoRequest::read(&mut Input::new(&row("info_request", desc))).unwrap()
}

fn stats(desc: &str) -> NodesStatsRequest {
    NodesStatsRequest::read(&mut Input::new(&row("stats_request", desc))).unwrap()
}

#[test]
fn info_answers_what_cat_nodes_asks_and_nothing_else() {
    let answer = local().info(&info("cat_nodes")).unwrap();
    let os = answer.os.expect("os asked");
    assert!(os.available_processors >= 1);
    let process = answer.process.expect("process asked");
    assert_eq!(process.id, i64::from(std::process::id()));
    assert!(answer.settings.is_none() && answer.transport.is_none());
    assert!(!answer.thread_pools && !answer.plugins);
    assert_eq!(answer.build.version, "3.10.0");
}

#[test]
fn pipeline_info_asked_alone_is_refused_by_name() {
    let refused = local().info(&info("ingest")).unwrap_err();
    assert_eq!(refused.kind, Some(ExceptionKind::Jdk(6)));
    let message = refused.message.unwrap();
    assert!(
        message.contains("[rust-1]") && message.contains("ingest"),
        "{message}"
    );
    for metrics in [vec!["search_pipelines"], vec!["ingest", "search_pipelines"]] {
        let mut asked = info("ingest");
        asked.metrics = metrics.iter().map(|m| (*m).to_owned()).collect();
        let refused = local().info(&asked).unwrap_err();
        assert!(
            refused.message.unwrap().contains("search_pipelines"),
            "{metrics:?}"
        );
    }
}

#[test]
fn every_metric_is_answered_with_pipeline_info_absent() {
    // `GET _nodes` asks for every metric, ingest among them.
    let answer = local().info(&info("all")).unwrap();
    assert!(answer.os.is_some() && answer.process.is_some() && answer.settings.is_some());
    assert!(answer.transport.is_some() && answer.thread_pools && answer.plugins);
    // No metric at all is a request for the node alone, not a pipeline check.
    let mut asked = info("ingest");
    asked.metrics.clear();
    let answer = local().info(&asked).unwrap();
    assert!(answer.os.is_none() && answer.settings.is_none());
}

#[test]
fn settings_transport_thread_pools_and_plugins_come_when_asked() {
    let mut asked = info("cat_nodes");
    asked.metrics = ["settings", "transport", "thread_pool", "plugins"]
        .map(String::from)
        .to_vec();
    let answer = local().info(&asked).unwrap();
    assert_eq!(
        answer.settings.unwrap(),
        [
            ("cluster.name".to_owned(), "oss-stock-rig".to_owned()),
            ("node.name".to_owned(), "rust-1".to_owned())
        ]
    );
    assert_eq!(answer.transport.unwrap().publish.port, 19310);
    assert!(answer.thread_pools && answer.plugins);
}

#[test]
fn stats_answer_every_asked_section_and_a_disk_for_the_info_service() {
    let answer = local().stats(&stats("cat_nodes")).unwrap();
    let indices = answer.indices.expect("indices asked");
    assert_eq!(indices.level, Level::Node);
    assert!(indices.stats.completion.is_some() && indices.stats.docs.is_some());
    assert!(answer.os.is_some() && answer.process.is_some() && answer.script.is_some());
    let fs = answer.fs.expect("fs asked");
    // A path stock's readers can take the least available of: on Linux the
    // directory the node runs from is always on a mount.
    if cfg!(target_os = "linux") {
        assert_eq!(fs.paths.len(), 1);
        assert!(fs.paths.first().unwrap().total > 0);
    }
    assert!(answer.transport.is_none() && !answer.thread_pools && !answer.breakers);

    let answer = local().stats(&stats("all")).unwrap();
    assert!(answer.transport.is_some() && answer.thread_pools && answer.breakers);
    assert_eq!(answer.indices.unwrap().level, Level::Unleveled);

    // Bits no flag names ask for no section, as Java's reader drops them.
    let mut asked = stats("shards_level");
    asked.indices.bits = 1 << 14;
    assert!(local().stats(&asked).unwrap().indices.is_none());

    let answer = local().stats(&stats("shards_level")).unwrap();
    let indices = answer.indices.unwrap();
    assert_eq!(indices.level, Level::Shards);
    assert!(indices.stats.search.is_none());
    assert!(answer.os.is_none() && answer.fs.is_none());
}

#[test]
fn an_unknown_level_is_refused_by_name() {
    let mut asked = stats("shards_level");
    asked.indices.levels = vec!["cluster".into()];
    let refused = local().stats(&asked).unwrap_err();
    assert!(refused.message.unwrap().contains("[cluster]"));
}

#[test]
fn usage_and_hot_threads_answer_empty_and_say_so() {
    let local = local();
    let asked = NodesUsageRequest::read(&mut Input::new(&row("usage_request", "all"))).unwrap();
    let usage = local.usage(&asked);
    assert_eq!(usage.rest, Some(Vec::new()));
    assert!(usage.aggregations && usage.since <= usage.timestamp);
    let asked =
        HotThreadsRequest::read(&mut Input::new(&row("hot_threads_request", "default"))).unwrap();
    let text = local.hot_threads(&asked).text;
    assert!(text.starts_with("Hot threads at "), "{text}");
    assert!(
        text.contains("interval=500ms") && text.contains("not sampled"),
        "{text}"
    );
}

// docs/specs/stock-rest AC-12
#[test]
fn the_http_listener_is_reported_once_it_is_up_and_only_when_asked() {
    let member = local();
    assert!(
        member.info(&info("all")).unwrap().http.is_none(),
        "not up yet"
    );
    let any = std::net::SocketAddr::from(([0, 0, 0, 0], 19210));
    member.serving_http(any, 100 << 20);
    member.serving_http(std::net::SocketAddr::from(([127, 0, 0, 2], 1)), 1);
    let http = member.info(&info("all")).unwrap().http.expect("asked");
    assert_eq!(http.bound.len(), 1);
    assert_eq!(http.bound[0].ip, any.ip());
    assert_eq!(http.bound[0].port, 19210);
    assert_eq!(
        (
            http.publish.ip,
            http.publish.host.as_str(),
            http.publish.port
        ),
        (IpAddr::V4(Ipv4Addr::LOCALHOST), "127.0.0.1", 19210),
        "every address publishes the transport's, with the listener's port"
    );
    assert_eq!(http.max_content_length, 100 << 20, "set once");
    assert!(
        member.info(&info("cat_nodes")).unwrap().http.is_some(),
        "_cat/nodes shows it"
    );
    let mut without = info("all");
    without.metrics.retain(|m| m != "http");
    assert!(member.info(&without).unwrap().http.is_none(), "not asked");
    let own = local();
    own.serving_http(std::net::SocketAddr::from(([127, 0, 0, 3], 9)), 7);
    let http = own.info(&info("all")).unwrap().http.unwrap();
    assert_eq!(http.publish.ip, IpAddr::V4(Ipv4Addr::new(127, 0, 0, 3)));
    assert_eq!(http.publish.host, "127.0.0.3");
}

#[test]
fn the_security_reload_broadcast_is_answered_as_reloaded() {
    use oss_stock_wire::nodes::config_update::{
        ACTION, ConfigUpdateNodeRequest, ConfigUpdateNodeResponse,
    };
    use oss_transport::frame::VariableHeader;
    use oss_transport::server::{Handlers, Request};
    use oss_transport::stream::Output;

    let mut handlers = Handlers::default();
    super::add_handlers(&mut handlers, &Arc::new(local()));
    let handler = handlers.get(ACTION).expect("the broadcast is answered");
    let asked = ConfigUpdateNodeRequest {
        config_types: vec!["internalusers".to_owned()],
        entity_names: Some(vec!["u-1".to_owned()]),
        ..ConfigUpdateNodeRequest::default()
    };
    let mut message = Vec::new();
    asked
        .write(&mut Output::new(&mut message, 1 << 10), WireVersion::SHELL)
        .expect("written");
    let variable = VariableHeader::default();
    let request = Request {
        action: ACTION,
        variable: &variable,
        message: &message,
        version: WireVersion::SHELL,
    };
    let mut answer = Vec::new();
    handler
        .handle(&request, &mut Output::new(&mut answer, 1 << 12))
        .expect("answered");
    let read = ConfigUpdateNodeResponse::read(&mut Input::new(&answer)).expect("read");
    assert_eq!(read.node.name, "rust-1");
    assert_eq!(read.updated, ["internalusers"]);
    assert_eq!(read.message, None);
    let refused = handler.handle(
        &Request {
            message: &message[..message.len() - 1],
            ..request
        },
        &mut Output::new(&mut Vec::new(), 1 << 12),
    );
    assert!(refused.is_err(), "a request cut short is refused");
}

#[test]
fn a_member_holding_stock_copies_reports_their_directory_as_its_data_path() {
    let root = oss_testkit::TempDir::new("stock-nodes-data-path");
    // Not there yet: made at start.
    let dir = root.path().join("stock");
    let node = local().node.clone();
    let traffic = Arc::new(Traffic::default());
    let local = Local::of_member(node, "oss-stock-rig", traffic, Some(&dir)).unwrap();
    let fs = local.host.fs();
    let paths: Vec<&str> = fs.paths.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths, [dir.to_str().unwrap()], "{fs:?}");
    assert!(fs.paths[0].total > 0);
}
