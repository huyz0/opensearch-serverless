//! The nodes-level codecs against what stock 3.10.0's own classes wrote
//! (`tests/fixtures/nodes.txt`, recorded by `NodesRecordings.java`), and the
//! nodes stats requests a real 3.10.0 cluster sent (`fixtures/stock-3.10.0`).
//! Requests are read and written back; responses are built here with the
//! recorder's values and must come out byte for byte.

// ARITH: indexes into fixture rows; an overflow panics the test in a debug
// build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use std::net::{IpAddr, Ipv4Addr};

use oss_stock_wire::Error;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::nodes::{
    Build, FsInfo, FsPath, HotThreadsRequest, Level, NodeHotThreads, NodeIndicesStats, NodeInfo,
    NodeStats, NodeUsage, NodesInfoRequest, NodesStatsRequest, NodesUsageRequest, OsInfo, OsStats,
    ProcessInfo, ProcessStats, ScriptStats, TransportInfo, TransportStats, actions,
};
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags, Flag};
use oss_testkit::stock_fixtures::{FixtureSet, Kind};
use oss_transport::frame;
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

const MAX: usize = 1 << 20;
const NOW: i64 = 1_766_620_800_000;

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

fn address() -> TransportAddress {
    TransportAddress {
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        host: "127.0.0.1".into(),
        port: 19310,
    }
}

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "rust-1".into(),
        id: "cnVzdC1tZW1iZXItMDAwMQ".into(),
        ephemeral_id: "ZXBoZW1lcmFsLTAwMDAwMQ".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: address(),
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

// ---- requests ----

#[test]
fn info_requests_read_their_metrics_and_write_back() {
    for desc in ["all", "cat_nodes", "ingest"] {
        let bytes = row("info_request", desc);
        let request = NodesInfoRequest::read(&mut Input::new(&bytes)).unwrap();
        assert_eq!(written(|out| request.write(out)), bytes, "{desc}");
    }
    let all = NodesInfoRequest::read(&mut Input::new(&row("info_request", "all"))).unwrap();
    assert_eq!(all.metrics.len(), 12);
    assert!(all.wants("ingest") && all.wants("search_pipelines"));
    assert_eq!(
        all.header.parent,
        TaskId {
            task: Some(("bWFuYWdlci0wMDAwMDAwMQ".into(), 42))
        }
    );
    let cat = NodesInfoRequest::read(&mut Input::new(&row("info_request", "cat_nodes"))).unwrap();
    assert_eq!(cat.header.node_ids, ["rust-1"]);
    assert_eq!(
        cat.header.timeout,
        Some(TimeValue {
            duration: 30,
            unit: 3
        })
    );
    assert!(cat.wants("jvm") && !cat.wants("ingest"));
}

#[test]
fn stats_requests_read_their_flags_and_write_back() {
    for desc in ["all", "cat_nodes", "shards_level"] {
        let bytes = row("stats_request", desc);
        let request = NodesStatsRequest::read(&mut Input::new(&bytes)).unwrap();
        assert_eq!(written(|out| request.write(out)), bytes, "{desc}");
    }
    let all = NodesStatsRequest::read(&mut Input::new(&row("stats_request", "all"))).unwrap();
    assert_eq!(all.indices.bits, CommonStatsFlags::all().bits);
    assert_eq!(all.indices.caches, [0]);
    assert_eq!(all.metrics.len(), 30);
    let shards =
        NodesStatsRequest::read(&mut Input::new(&row("stats_request", "shards_level"))).unwrap();
    assert!(shards.indices.has(Flag::Docs) && shards.indices.has(Flag::Store));
    assert!(!shards.indices.has(Flag::Search));
    assert_eq!(shards.indices.groups, ["g1"]);
    assert_eq!(Level::of(&shards.indices).unwrap(), Level::Shards);
    assert!(shards.file_cache_detailed);
}

#[test]
fn usage_and_hot_threads_requests_write_back() {
    let bytes = row("usage_request", "all");
    let usage = NodesUsageRequest::read(&mut Input::new(&bytes)).unwrap();
    assert!(usage.rest_actions && usage.aggregations);
    assert_eq!(written(|out| usage.write(out)), bytes);
    let bytes = row("hot_threads_request", "default");
    let hot = HotThreadsRequest::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(
        (hot.threads, hot.kind.as_str(), hot.snapshots),
        (3, "cpu", 10)
    );
    assert_eq!(hot.interval, TimeValue::millis(500));
    assert_eq!(written(|out| hot.write(out)), bytes);
}

#[test]
fn a_request_with_bytes_left_over_is_refused() {
    let mut bytes = row("usage_request", "all");
    bytes.push(0);
    assert!(NodesUsageRequest::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn an_unknown_level_or_cache_type_is_refused_by_name() {
    let flags = CommonStatsFlags {
        by_level: true,
        levels: vec!["cluster".into()],
        ..CommonStatsFlags::default()
    };
    assert_eq!(
        Level::of(&flags).unwrap_err().to_string(),
        "a node stats level [cluster] is not supported"
    );
    let mut flags = CommonStatsFlags::all();
    flags.caches = vec![1];
    let bytes = written(|out| flags.write(out));
    assert!(
        CommonStatsFlags::read(&mut Input::new(&bytes))
            .unwrap_err()
            .to_string()
            .contains("a cache type [1]")
    );
}

#[test]
fn the_stats_requests_a_real_cluster_sent_are_read() {
    let set = FixtureSet::recorded("3.10.0", "three-nodes").unwrap();
    let mut seen = 0;
    for entry in set.frames(actions::STATS, Kind::Request) {
        let bytes = set.bytes(entry).unwrap();
        let frame = frame::decode(&bytes, 64 << 20).unwrap();
        let request = NodesStatsRequest::read(&mut Input::new(&frame.message))
            .unwrap_or_else(|e| panic!("{}: {e}", entry.file));
        assert_eq!(
            written(|out| request.write(out)),
            &frame.message[..],
            "{}",
            entry.file
        );
        // The cluster info service polls disk use and shard sizes.
        assert!(request.wants("fs"), "{}", entry.file);
        assert!(!request.wants("not_a_metric"), "{}", entry.file);
        seen += 1;
    }
    assert!(seen > 0);
}

// ---- info ----

fn os_info() -> OsInfo {
    OsInfo {
        refresh_interval: 1000,
        available_processors: 4,
        allocated_processors: 4,
        name: Some("Linux".into()),
        pretty_name: Some("Ubuntu 24.04 LTS".into()),
        arch: Some("amd64".into()),
        version: Some("6.8.0".into()),
    }
}

fn process_info() -> ProcessInfo {
    ProcessInfo {
        refresh_interval: 1000,
        id: 4242,
        mlockall: false,
    }
}

fn transport_info() -> TransportInfo {
    TransportInfo {
        bound: vec![address()],
        publish: address(),
    }
}

fn info(full: bool) -> NodeInfo {
    NodeInfo {
        node: node(),
        version: WireVersion::SHELL,
        build: Build {
            distribution: "oss-stock".into(),
            kind: "tar".into(),
            hash: "0".repeat(40),
            date: "2026-12-25T00:00:00Z".into(),
            snapshot: false,
            version: "3.10.0".into(),
        },
        total_indexing_buffer: None,
        settings: full.then(|| {
            vec![
                ("cluster.name".into(), "oss-stock-rig".into()),
                ("node.name".into(), "rust-1".into()),
            ]
        }),
        os: full.then(os_info),
        process: full.then(process_info),
        thread_pools: full,
        transport: full.then(transport_info),
        http: None,
        plugins: full,
    }
}

#[test]
fn info_parts_write_as_stock_does() {
    assert_eq!(written(|o| os_info().write(o)), row("os_info", "linux"));
    assert_eq!(
        written(|o| process_info().write(o)),
        row("process_info", "pid")
    );
    assert_eq!(
        written(|o| transport_info().write(o)),
        row("transport_info", "one")
    );
}

#[test]
fn node_info_writes_as_stock_does() {
    assert_eq!(
        written(|o| info(true).write(o)),
        row("info_response", "member")
    );
    assert_eq!(
        written(|o| info(false).write(o)),
        row("info_response", "bare")
    );
}

// ---- stats ----

fn os_stats() -> OsStats {
    OsStats {
        timestamp: NOW,
        cpu_percent: 7,
        load_average: Some([0.5, 0.25, 0.125]),
        mem: (16 << 30, 8 << 30),
        swap: (2 << 30, 1 << 30),
    }
}

fn process_stats() -> ProcessStats {
    ProcessStats {
        timestamp: NOW,
        open_file_descriptors: 87,
        max_file_descriptors: 1_048_576,
        cpu: Some((3, 12345)),
        total_virtual: Some(1 << 32),
    }
}

fn fs() -> FsInfo {
    FsInfo {
        timestamp: NOW,
        paths: vec![FsPath {
            path: "/srv/rust-1".into(),
            mount: "/ (/dev/sda1)".into(),
            kind: "ext4".into(),
            total: 100 << 30,
            free: 40 << 30,
            available: 30 << 30,
        }],
    }
}

fn transport_stats() -> TransportStats {
    TransportStats {
        server_open: 13,
        total_outbound_connections: 13,
        rx_count: 100,
        rx_size: 20000,
        tx_count: 90,
        tx_size: 15000,
    }
}

#[test]
fn empty_lists_write_as_stock_does() {
    // Thread pool info and stats, and the breakers: one empty list each;
    // plugins and modules: two.
    for (kind, desc) in [
        ("thread_pool_info", "empty"),
        ("thread_pool_stats", "empty"),
        ("breaker_stats", "empty"),
    ] {
        assert_eq!(row(kind, desc), [0], "{kind}");
    }
    assert_eq!(row("plugins_info", "empty"), [0, 0]);
    // The responses write them in place, so their rows also hold them.
    let mut info = info(true);
    info.thread_pools = false;
    info.plugins = false;
    assert_ne!(written(|o| info.write(o)), row("info_response", "member"));
}

#[test]
fn the_fixed_layout_is_the_only_version_accepted() {
    // The codecs write 3.10.0's layout with no version gate; the transport
    // must accept no other version for that to hold.
    assert_eq!(WireVersion::ACCEPTED, [WireVersion::SHELL]);
}

#[test]
fn stats_parts_write_as_stock_does() {
    assert_eq!(written(|o| os_stats().write(o)), row("os_stats", "linux"));
    assert_eq!(
        written(|o| process_stats().write(o)),
        row("process_stats", "self")
    );
    assert_eq!(written(|o| fs().write(o)), row("fs_stats", "one_path"));
    assert_eq!(
        written(|o| transport_stats().write(o)),
        row("transport_stats", "counts")
    );
    assert_eq!(
        written(|o| ScriptStats::default().write(o)),
        row("script_stats", "zero")
    );
}

#[test]
fn every_empty_section_writes_as_stock_does() {
    let names = [
        (Flag::Store, "Store"),
        (Flag::Indexing, "Indexing"),
        (Flag::Get, "Get"),
        (Flag::Search, "Search"),
        (Flag::Merge, "Merge"),
        (Flag::Flush, "Flush"),
        (Flag::Refresh, "Refresh"),
        (Flag::QueryCache, "QueryCache"),
        (Flag::FieldData, "FieldData"),
        (Flag::Docs, "Docs"),
        (Flag::Warmer, "Warmer"),
        (Flag::Completion, "Completion"),
        (Flag::Segments, "Segments"),
        (Flag::Translog, "Translog"),
        (Flag::RequestCache, "RequestCache"),
        (Flag::Recovery, "Recovery"),
    ];
    assert_eq!(names.len(), Flag::ALL.len());
    for (flag, name) in names {
        let flags = CommonStatsFlags {
            bits: 1 << flag as u32,
            ..CommonStatsFlags::default()
        };
        let stats = CommonStats::for_flags(&flags);
        assert_eq!(
            written(|o| stats.write(o)),
            row("common_stats", name),
            "{name}"
        );
    }
    let all = CommonStats::for_flags(&CommonStatsFlags::all());
    assert_eq!(written(|o| all.write(o)), row("common_stats", "ALL"));
}

#[test]
fn indices_stats_write_each_level_as_stock_does() {
    let mut flags = CommonStatsFlags::all();
    let unleveled = NodeIndicesStats::empty(&flags).unwrap();
    assert_eq!(unleveled.level, Level::Unleveled);
    assert_eq!(
        written(|o| unleveled.write(o)),
        row("indices_stats", "all_unleveled")
    );
    flags.by_level = true;
    let node = NodeIndicesStats::empty(&flags).unwrap();
    assert_eq!(written(|o| node.write(o)), row("indices_stats", "all_node"));
    let docs = CommonStatsFlags {
        bits: 1 << Flag::Docs as u32,
        by_level: true,
        levels: vec!["indices".into()],
        ..CommonStatsFlags::default()
    };
    let by_index = NodeIndicesStats::empty(&docs).unwrap();
    assert_eq!(
        written(|o| by_index.write(o)),
        row("indices_stats", "docs_indices")
    );
    let docs = CommonStatsFlags {
        levels: vec!["shards".into()],
        ..docs
    };
    let by_shard = NodeIndicesStats::empty(&docs).unwrap();
    assert_eq!(
        written(|o| by_shard.write(o)),
        row("indices_stats", "docs_shards")
    );
}

#[test]
fn node_stats_write_as_stock_does() {
    let bare = NodeStats {
        node: node(),
        timestamp: NOW,
        indices: None,
        os: None,
        process: None,
        thread_pools: false,
        fs: None,
        transport: None,
        breakers: false,
        script: None,
    };
    assert_eq!(written(|o| bare.write(o)), row("stats_response", "bare"));
    let flags = CommonStatsFlags {
        by_level: true,
        ..CommonStatsFlags::all()
    };
    let member = NodeStats {
        indices: Some(NodeIndicesStats::empty(&flags).unwrap()),
        os: Some(os_stats()),
        process: Some(process_stats()),
        thread_pools: true,
        fs: Some(fs()),
        transport: Some(transport_stats()),
        breakers: true,
        script: Some(ScriptStats::default()),
        ..bare
    };
    assert_eq!(
        written(|o| member.write(o)),
        row("stats_response", "member_cat")
    );
}

// ---- usage and hot threads ----

#[test]
fn usage_and_hot_threads_write_as_stock_does() {
    let usage = NodeUsage {
        node: node(),
        timestamp: NOW,
        since: 1_766_610_000_000,
        rest: Some(Vec::new()),
        aggregations: true,
    };
    assert_eq!(written(|o| usage.write(o)), row("usage_response", "empty"));
    let none = NodeUsage {
        rest: None,
        aggregations: false,
        ..usage
    };
    assert_eq!(written(|o| none.write(o)), row("usage_response", "null"));
    let hot = NodeHotThreads {
        node: node(),
        text: "::: {rust-1}\n   no hot threads\n".into(),
    };
    assert_eq!(
        written(|o| hot.write(o)),
        row("hot_threads_response", "text")
    );
}
