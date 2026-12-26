//! A Java node's `http` and `plugins` info against what stock 3.10.0's own
//! classes wrote (`tests/fixtures/nodes.txt`, `NodesRecordings.java`): read,
//! checked against the recorder's values, and written back byte for byte.

// ARITH: indexes into fixture rows; an overflow panics the test in a debug
// build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use oss_stock_wire::Error;
use oss_stock_wire::generic::GenericValue;
use oss_stock_wire::nodes::{HttpInfo, NodeInfo, PeerInfo, PluginsAndModules};
use oss_transport::stream::{Input, Output};

const MAX: usize = 1 << 20;

fn row(kind: &str, desc: &str) -> Vec<u8> {
    let line = include_str!("fixtures/nodes.txt")
        .lines()
        .find(|line| line.starts_with(&format!("{kind}\t{desc}\t")))
        .unwrap_or_else(|| panic!("no row {kind} {desc}"));
    let hex = line.rsplit('\t').next().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn written(write: impl FnOnce(&mut Output<'_>) -> Result<(), Error>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, MAX)).unwrap();
    buf
}

#[test]
fn http_info_reads_and_writes_back() {
    let bytes = row("http_info", "one");
    let mut input = Input::new(&bytes);
    let http = HttpInfo::read(&mut input).unwrap();
    input.finish("http").unwrap();
    assert_eq!(http.publish.port, 19200);
    assert_eq!(http.publish.host, "127.0.0.1");
    assert_eq!(http.bound.len(), 1);
    assert_eq!(http.max_content_length, 104_857_600);
    assert_eq!(written(|o| http.write(o)), bytes);
}

#[test]
fn plugins_read_with_their_extensions_and_write_back() {
    let bytes = row("plugins_info", "security");
    let mut input = Input::new(&bytes);
    let plugins = PluginsAndModules::read(&mut input).unwrap();
    input.finish("plugins").unwrap();
    let names: Vec<&str> = plugins.plugins.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["opensearch-neural-search", "opensearch-security"]);
    assert!(plugins.has_plugin("opensearch-security"));
    assert!(
        !plugins.has_plugin("transport-netty4"),
        "a module is not a plugin"
    );
    let neural = &plugins.plugins[0];
    assert_eq!(neural.folder, "neural-search");
    assert_eq!(neural.extended, ["opensearch-knn", "opensearch-ml"]);
    assert_eq!(
        neural.opensearch_versions,
        GenericValue::List(vec![GenericValue::SemverRange("3.10.0".into())])
    );
    assert_eq!(plugins.plugins[1].folder, "opensearch-security");
    assert_eq!(plugins.modules[0].name, "transport-netty4");
    assert_eq!(written(|o| plugins.write(o)), bytes);
    assert_eq!(
        PluginsAndModules::read(&mut Input::new(&row("plugins_info", "empty"))).unwrap(),
        PluginsAndModules::default()
    );
}

#[test]
fn a_java_nodes_http_and_plugins_info_reads_and_writes_back() {
    let bytes = row("info_response", "java_http_plugins");
    let info = PeerInfo::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(info.node.name, "rust-1");
    assert_eq!(info.build.version, "3.10.0");
    assert_eq!(info.http.as_ref().unwrap().publish.port, 19200);
    assert!(
        info.plugins
            .as_ref()
            .unwrap()
            .has_plugin("opensearch-security")
    );
    assert_eq!(written(|o| info.write(o)), bytes);

    let bare = PeerInfo::read(&mut Input::new(&row("info_response", "bare"))).unwrap();
    assert!(bare.http.is_none() && bare.plugins.is_none());
}

#[test]
fn a_section_not_asked_for_is_refused_by_name() {
    let bytes = row("info_response", "member");
    match PeerInfo::read(&mut Input::new(&bytes)) {
        Err(Error::Unsupported { name, .. }) => assert_eq!(name, "settings"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_cut_or_padded_answer_is_refused() {
    let bytes = row("info_response", "java_http_plugins");
    for len in [0, bytes.len() / 2, bytes.len() - 1] {
        assert!(
            PeerInfo::read(&mut Input::new(&bytes[..len])).is_err(),
            "{len}"
        );
    }
    let mut padded = bytes.clone();
    padded.push(0);
    assert!(PeerInfo::read(&mut Input::new(&padded)).is_err());
}

// docs/specs/stock-rest AC-12
#[test]
fn a_member_serving_http_reports_it_as_a_java_node_reads_it() {
    let bare = row("info_response", "bare");
    let java = PeerInfo::read(&mut Input::new(&bare)).unwrap();
    let mut publish = java.node.address.clone();
    publish.port = 19210;
    let http = HttpInfo {
        bound: vec![publish.clone()],
        publish,
        max_content_length: 104_857_600,
    };
    let member = NodeInfo {
        node: java.node.clone(),
        version: java.version,
        build: java.build.clone(),
        total_indexing_buffer: None,
        settings: None,
        os: None,
        process: None,
        thread_pools: false,
        transport: None,
        http: Some(http.clone()),
        plugins: false,
    };
    let bytes = written(|o| member.write(o));
    let read = PeerInfo::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(read.http, Some(http.clone()));
    assert_eq!(read.node, java.node);
    // The bare answer, whose last five flags are http, plugins, ingest,
    // aggregations and search pipelines, with http present and its section
    // as stock writes it.
    let section = written(|o| http.write(o));
    let (head, tail) = bytes.split_at(bare.len() - 5);
    assert_eq!(head, &bare[..bare.len() - 5]);
    assert_eq!(tail[0], 1, "present");
    assert_eq!(&tail[1..=section.len()], section.as_slice());
    assert_eq!(&tail[section.len() + 1..], &bare[bare.len() - 4..]);
}
