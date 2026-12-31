//! Resolution as the Java's `IndexNameExpressionResolverTests` expects it.

use std::sync::Arc;

use crate::blocks::ClusterBlocks;
use crate::customs::common::Index;
use crate::customs::data_streams::{DataStream, DataStreams};
use crate::metadata::alias::AliasMetadata;
use crate::metadata::coordination::CoordinationMetadata;
use crate::metadata::index::IndexMetadata;
use crate::metadata::parts::{SplitShardsMetadata, StringMap};
use crate::{
    ClusterState, DiscoveryNodes, GenericValue, Map, Metadata, RoutingTable, SettingValue, Settings,
};

use super::{Options, ResolveError, concrete_index_names, simple_match};

fn index(name: &str, closed: bool, hidden: bool, aliases: &[(&str, bool)]) -> IndexMetadata {
    let mut settings = Settings::default();
    if hidden {
        settings
            .0
            .insert("index.hidden".into(), SettingValue::String("true".into()));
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
        aliases: aliases
            .iter()
            .map(|(alias, hidden)| {
                (
                    (*alias).to_owned(),
                    AliasMetadata {
                        alias: (*alias).to_owned(),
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

/// logs-1, logs-2 (closed), metrics, .hidden-1 (hidden), backing index
/// .ds-events-1 (hidden) of data stream `events`; alias `logs` on both
/// logs indices, hidden alias `secret` on metrics.
fn state() -> ClusterState {
    let indices = [
        index("logs-1", false, false, &[("logs", false)]),
        index("logs-2", true, false, &[("logs", false)]),
        index("metrics", false, false, &[("secret", true)]),
        index(".hidden-1", false, true, &[]),
        index(".ds-events-1", false, true, &[]),
    ];
    let mut customs: Map<String, Box<dyn crate::Custom>> = Map::new();
    let streams = DataStreams {
        data_streams: [(
            "events".to_owned(),
            DataStream {
                name: "events".into(),
                timestamp_field: "@timestamp".into(),
                indices: vec![Index {
                    name: ".ds-events-1".into(),
                    uuid: "u".into(),
                }],
                generation: 1,
            },
        )]
        .into_iter()
        .collect(),
    };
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

/// `IndicesOptions.strictExpandOpenAndForbidClosed()`'s neighbour
/// `strictExpandOpen()`: missing names fail, open indices only.
const STRICT_OPEN: Options = Options {
    ignore_unavailable: false,
    allow_no_indices: true,
    ignore_aliases: false,
    allow_aliases_to_multiple_indices: true,
    forbid_closed_indices: false,
    ignore_throttled: false,
    expand_open: true,
    expand_closed: false,
    expand_hidden: false,
    include_data_streams: true,
};

fn names(options: &Options, expressions: &[&str]) -> Result<Vec<String>, ResolveError> {
    let expressions: Vec<String> = expressions.iter().map(|e| (*e).to_owned()).collect();
    concrete_index_names(&state(), options, &expressions)
}

fn ok(options: &Options, expressions: &[&str]) -> Vec<String> {
    names(options, expressions).unwrap()
}

#[test]
fn every_index_is_the_visible_ones_the_states_ask_for() {
    // A data stream is not hidden, so its hidden backing index comes in
    // through it when data streams are included.
    assert_eq!(ok(&STRICT_OPEN, &[]), [".ds-events-1", "logs-1", "metrics"]);
    assert_eq!(
        ok(&STRICT_OPEN, &["*"]),
        [".ds-events-1", "logs-1", "metrics"]
    );
    let no_streams = Options {
        include_data_streams: false,
        ..STRICT_OPEN
    };
    assert_eq!(ok(&no_streams, &["_all"]), ["logs-1", "metrics"]);
    let all = Options {
        expand_closed: true,
        expand_hidden: true,
        ..STRICT_OPEN
    };
    assert_eq!(
        ok(&all, &["*"]),
        [".ds-events-1", ".hidden-1", "logs-1", "logs-2", "metrics"]
    );
    let closed = Options {
        expand_open: false,
        expand_closed: true,
        ..STRICT_OPEN
    };
    assert_eq!(ok(&closed, &["_all"]), ["logs-2"]);
}

#[test]
fn patterns_expand_and_exclusions_after_one_take_out() {
    assert_eq!(ok(&STRICT_OPEN, &["logs-*"]), ["logs-1"]);
    assert_eq!(
        ok(&STRICT_OPEN, &["*", "-metrics"]),
        [".ds-events-1", "logs-1"]
    );
    assert_eq!(ok(&STRICT_OPEN, &["l*", "-logs-*"]), Vec::<String>::new());
    // A dash before any pattern is a name.
    assert!(matches!(
        names(&STRICT_OPEN, &["-metrics", "logs-1"]),
        Err(ResolveError::IndexNotFound { index: Some(i), .. }) if i == "-metrics"
    ));
    // A hidden index is matched by a pattern that starts with a dot.
    assert_eq!(ok(&STRICT_OPEN, &[".hid*"]), [".hidden-1"]);
    assert_eq!(ok(&STRICT_OPEN, &["*hid*"]), Vec::<String>::new());
}

#[test]
fn aliases_and_data_streams_stand_for_their_indices() {
    assert_eq!(ok(&STRICT_OPEN, &["logs"]), ["logs-1", "logs-2"]);
    assert_eq!(ok(&STRICT_OPEN, &["secret"]), ["metrics"]);
    assert_eq!(
        ok(&STRICT_OPEN, &["sec*"]),
        Vec::<String>::new(),
        "a hidden alias"
    );
    assert_eq!(ok(&STRICT_OPEN, &["events"]), [".ds-events-1"]);
    assert_eq!(ok(&STRICT_OPEN, &["ev*"]), [".ds-events-1"]);
    let no_streams = Options {
        include_data_streams: false,
        ..STRICT_OPEN
    };
    assert!(matches!(
        names(&no_streams, &["events"]),
        Err(ResolveError::IndexNotFound { index: Some(i), .. }) if i == "events"
    ));
    let single = Options {
        allow_aliases_to_multiple_indices: false,
        ..STRICT_OPEN
    };
    assert_eq!(
        names(&single, &["logs"]),
        Err(ResolveError::IllegalArgument(
            "alias [logs] has more than one index associated with it [logs-1, logs-2], can't execute a single index op"
                .to_owned()
        ))
    );
    let no_aliases = Options {
        ignore_aliases: true,
        ..STRICT_OPEN
    };
    assert_eq!(
        names(&no_aliases, &["logs"]),
        Err(ResolveError::IllegalArgument(
            "The provided expression [logs] matches an alias, specify the corresponding concrete indices instead."
                .to_owned()
        ))
    );
}

#[test]
fn missing_and_closed_follow_the_options() {
    assert_eq!(
        names(&STRICT_OPEN, &["nope"]),
        Err(ResolveError::IndexNotFound {
            index: Some("nope".into()),
            reason: "no such index"
        })
    );
    let lenient = Options {
        ignore_unavailable: true,
        ..STRICT_OPEN
    };
    assert_eq!(ok(&lenient, &["nope", "metrics"]), ["metrics"]);
    let strict_none = Options {
        allow_no_indices: false,
        ..STRICT_OPEN
    };
    assert_eq!(
        names(&strict_none, &["x*"]),
        Err(ResolveError::IndexNotFound {
            index: Some("x*".into()),
            reason: "no such index"
        })
    );
    let forbid = Options {
        forbid_closed_indices: true,
        ..STRICT_OPEN
    };
    assert_eq!(
        names(&forbid, &["logs-2"]),
        Err(ResolveError::IndexClosed("logs-2".into()))
    );
    assert_eq!(
        ok(
            &Options {
                ignore_unavailable: true,
                ..forbid
            },
            &["logs-2", "metrics"]
        ),
        ["metrics"]
    );
    assert_eq!(
        names(&STRICT_OPEN, &["_bad"]),
        Err(ResolveError::InvalidIndexName {
            index: "_bad".into(),
            reason: "must not start with '_'."
        })
    );
    assert!(matches!(
        names(&STRICT_OPEN, &["<logs-{now/d}>"]),
        Err(ResolveError::Unsupported(m)) if m.contains("date math")
    ));
}

#[test]
fn a_frozen_index_is_left_out_when_throttled_ones_are_ignored() {
    let mut state = state();
    let mut frozen = index("cold", false, false, &[]);
    frozen
        .settings
        .0
        .insert("index.frozen".into(), SettingValue::String("true".into()));
    state
        .metadata
        .indices
        .insert("cold".into(), Arc::new(frozen));
    let throttled = Options {
        ignore_throttled: true,
        ..STRICT_OPEN
    };
    let cold = ["cold".to_owned()];
    assert!(
        concrete_index_names(&state, &throttled, &cold)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        concrete_index_names(&state, &STRICT_OPEN, &cold).unwrap(),
        cold
    );
}

#[test]
fn simple_match_is_globs_star() {
    for (pattern, name, hit) in [
        ("*", "", true),
        ("a*", "abc", true),
        ("*c", "abc", true),
        ("a*c", "abbbc", true),
        ("a*b*c", "aXbYc", true),
        ("a**c", "ac", true),
        ("a*c", "acb", false),
        ("abc", "abd", false),
        ("", "a", false),
        ("ab*b", "ab", false),
    ] {
        assert_eq!(simple_match(pattern, name), hit, "{pattern} {name}");
    }
}

#[test]
fn a_data_stream_with_no_index_in_the_state_is_no_name() {
    let mut state = state();
    state.metadata.indices = Map::new();
    let strict = Options {
        allow_no_indices: false,
        ..STRICT_OPEN
    };
    assert_eq!(
        concrete_index_names(&state, &strict, &["events".to_owned()]),
        Err(ResolveError::IndexNotFound {
            index: Some("events".into()),
            reason: "no such index"
        })
    );
    assert_eq!(
        concrete_index_names(&state, &strict, &[]).map_err(|e| e.java()),
        Err((
            "IndexNotFoundException",
            "no such index [null] and no indices exist".to_owned()
        ))
    );
}
