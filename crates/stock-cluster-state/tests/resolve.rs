//! Index resolution against what 3.10.0's own `IndexNameExpressionResolver`
//! resolves (`fixtures/resolve/resolve.txt`, written by
//! `ResolveRecordings.java` over the same state).

use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlocks;
use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::customs::data_streams::{DataStream, DataStreams};
use oss_stock_cluster_state::metadata::alias::AliasMetadata;
use oss_stock_cluster_state::metadata::coordination::CoordinationMetadata;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::{SplitShardsMetadata, StringMap};
use oss_stock_cluster_state::resolve::{Options, concrete_index_names};
use oss_stock_cluster_state::{
    ClusterState, Custom, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, SettingValue,
    Settings,
};

fn index(name: &str, closed: bool, flags: &[&str], alias: Option<(&str, bool)>) -> IndexMetadata {
    let mut settings = Settings::default();
    for flag in flags {
        settings
            .0
            .insert(format!("index.{flag}"), SettingValue::String("true".into()));
    }
    IndexMetadata {
        name: name.into(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: u8::from(closed),
        settings,
        mappings: Map::new(),
        aliases: alias
            .into_iter()
            .map(|(alias, hidden)| {
                (
                    alias.to_owned(),
                    AliasMetadata {
                        alias: alias.to_owned(),
                        filter: None,
                        index_routing: None,
                        search_routing: None,
                        write_index: None,
                        is_hidden: hidden.then_some(true),
                    },
                )
            })
            .collect(),
        custom_data: Map::new(),
        in_sync_allocation_ids: Map::new(),
        rollover_infos: Map::new(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms: Map::new(),
    }
}

/// The state `ResolveRecordings.java` builds.
fn state() -> ClusterState {
    let indices = [
        index("logs-1", false, &[], Some(("logs", false))),
        index("logs-2", true, &[], Some(("logs", false))),
        index("metrics", false, &[], Some(("secret", true))),
        index(".hidden-1", false, &["hidden"], None),
        index("cold", false, &["frozen"], None),
        index(".ds-events-1", false, &["hidden"], None),
    ];
    let streams = DataStreams {
        data_streams: [(
            "events".to_owned(),
            DataStream {
                name: "events".into(),
                timestamp_field: "@timestamp".into(),
                indices: vec![Index {
                    name: ".ds-events-1".into(),
                    uuid: ".ds-events-1-uuid".into(),
                }],
                generation: 1,
            },
        )]
        .into_iter()
        .collect(),
    };
    let mut customs: Map<String, Box<dyn Custom>> = Map::new();
    customs.insert("data_stream".to_owned(), Box::new(streams));
    ClusterState {
        cluster_name: "rig".to_owned(),
        version: 1,
        state_uuid: "u".to_owned(),
        metadata: Metadata {
            version: 1,
            cluster_uuid: "c".to_owned(),
            cluster_uuid_committed: true,
            coordination: CoordinationMetadata::default(),
            transient_settings: Settings::default(),
            persistent_settings: Settings::default(),
            hashes_of_consistent_settings: StringMap(GenericValue::Map {
                tag: 10,
                entries: Vec::new(),
            }),
            indices: indices
                .into_iter()
                .map(|i| (i.name.clone(), Arc::new(i)))
                .collect(),
            templates: Map::new(),
            customs,
        },
        routing_table: RoutingTable {
            version: 1,
            indices: Map::new(),
        },
        nodes: DiscoveryNodes::default(),
        blocks: ClusterBlocks::default(),
        customs: Map::new(),
        minimum_cluster_manager_nodes: -1,
    }
}

fn options(flags: &str, wildcards: &str, data_streams: &str) -> Options {
    let has = |set: &str, name: &str| set.split(',').any(|f| f == name);
    Options {
        ignore_unavailable: has(flags, "IGNORE_UNAVAILABLE"),
        allow_no_indices: has(flags, "ALLOW_NO_INDICES"),
        ignore_aliases: has(flags, "IGNORE_ALIASES"),
        allow_aliases_to_multiple_indices: !has(flags, "FORBID_ALIASES_TO_MULTIPLE_INDICES"),
        forbid_closed_indices: has(flags, "FORBID_CLOSED_INDICES"),
        ignore_throttled: has(flags, "IGNORE_THROTTLED"),
        expand_open: has(wildcards, "OPEN"),
        expand_closed: has(wildcards, "CLOSED"),
        expand_hidden: has(wildcards, "HIDDEN"),
        include_data_streams: data_streams == "true",
    }
}

#[test]
fn every_recorded_resolution_is_the_javas() {
    let state = state();
    let mut none = state.clone();
    none.metadata.indices = Map::new();
    none.metadata.customs = Map::new();
    let mut checked = 0;
    for line in include_str!("fixtures/resolve/resolve.txt").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [flags, wildcards, streams, expressions, expected] = fields[..] else {
            panic!("a row of five fields: {line}");
        };
        let expressions: Vec<String> = if expressions == "(none)" {
            Vec::new()
        } else {
            expressions.split('|').map(str::to_owned).collect()
        };
        let (state, flags) = match flags.strip_prefix("empty:") {
            Some(flags) => (&none, flags),
            None => (&state, flags),
        };
        let got =
            match concrete_index_names(state, &options(flags, wildcards, streams), &expressions) {
                Ok(names) => names.join(","),
                Err(e) => {
                    let (class, message) = e.java();
                    format!("!{class}:{message}")
                }
            };
        assert_eq!(got, expected, "{line}");
        checked += 1;
    }
    assert_eq!(checked, 1173);
}
