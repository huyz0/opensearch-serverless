//! The parts of a state a `cluster:monitor/state` request asks for, against
//! the answers stock 3.10.0's `TransportClusterStateAction.buildResponse`
//! built over the recorded `single-node/state-14`
//! (`crates/stock-wire/tests/fixtures/cluster-state.txt`).

#[allow(dead_code, reason = "this file reads one recorded state alone")]
mod support;

use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
use oss_stock_cluster_state::resolve::{Options, concrete_index_names};
use oss_stock_cluster_state::view::{Parts, view};
use oss_stock_cluster_state::{ClusterState, CustomRegistry, WireCtx};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn java(desc: &str) -> Vec<u8> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../stock-wire/tests/fixtures/cluster-state.txt"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some("response") && parts.next() == Some(desc)).then(|| parts.next())
        })
        .flatten()
        .unwrap_or_else(|| panic!("no response {desc} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

/// The state Java answered with: `ClusterStateResponse` is the cluster
/// name, a present flag, the state and a timed-out flag.
fn answered(desc: &str, registry: &CustomRegistry) -> ClusterState {
    let bytes = java(desc);
    let ctx = WireCtx::new(WireVersion::SHELL, registry).unwrap();
    let mut input = Input::new(&bytes);
    assert_eq!(input.string("name").unwrap(), "fixtures");
    assert!(input.bool("present").unwrap());
    let state = ClusterState::read(&mut input, &ctx).unwrap();
    assert!(!input.bool("timed out").unwrap());
    input.finish("an answer").unwrap();
    state
}

fn recorded(registry: &CustomRegistry) -> ClusterState {
    let ctx = WireCtx::new(WireVersion::SHELL, registry).unwrap();
    ClusterState::from_bytes(&support::read("single-node", "state-14"), &ctx).unwrap()
}

/// `IndicesOptions.lenientExpandOpen()`, the request's default, with data
/// streams as `ClusterStateRequest.includeDataStreams()` says.
const LENIENT_OPEN: Options = Options {
    ignore_unavailable: true,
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

const NOTHING: Parts = Parts {
    nodes: false,
    routing_table: false,
    metadata: false,
    blocks: false,
    customs: false,
};

/// The view of the recorded state for `parts` and `expressions`, resolved
/// only when Java resolves them.
fn ours(state: &ClusterState, parts: Parts, expressions: &[&str]) -> ClusterState {
    let expressions: Vec<String> = expressions.iter().map(|e| (*e).to_owned()).collect();
    let names = (parts.resolves_indices() && !expressions.is_empty())
        .then(|| concrete_index_names(state, &LENIENT_OPEN, &expressions).unwrap());
    view(state, parts, names.as_deref())
}

#[test]
fn each_answer_equals_the_one_java_built() {
    let registry = support::registry();
    let state = recorded(&registry);
    let cases: [(&str, Parts, &[&str]); 7] = [
        (
            "everything",
            Parts {
                nodes: true,
                routing_table: true,
                metadata: true,
                blocks: true,
                customs: true,
            },
            &[],
        ),
        (
            "metadata_of_logs",
            Parts {
                metadata: true,
                ..NOTHING
            },
            &["logs"],
        ),
        (
            "routing_of_pattern",
            Parts {
                routing_table: true,
                ..NOTHING
            },
            &["l*"],
        ),
        (
            "nodes_and_blocks",
            Parts {
                nodes: true,
                blocks: true,
                ..NOTHING
            },
            &[],
        ),
        (
            "nodes_of_missing",
            Parts {
                nodes: true,
                ..NOTHING
            },
            &["missing"],
        ),
        (
            "customs",
            Parts {
                customs: true,
                ..NOTHING
            },
            &[],
        ),
        ("nothing", NOTHING, &[]),
    ];
    for (desc, parts, expressions) in cases {
        assert_eq!(
            ours(&state, parts, expressions),
            answered(desc, &registry),
            "{desc}"
        );
    }
}

#[test]
fn the_recorded_answers_differ_from_each_other_where_the_parts_do() {
    // Guards the differential test: were every answer the same, it would
    // not tell the parts apart.
    let registry = support::registry();
    let state = recorded(&registry);
    let nothing = answered("nothing", &registry);
    assert_ne!(answered("everything", &registry), nothing);
    assert_ne!(
        answered("metadata_of_logs", &registry).metadata,
        nothing.metadata
    );
    assert_ne!(
        answered("routing_of_pattern", &registry).routing_table,
        state.routing_table,
        "a pattern keeps fewer indices than the state has"
    );
    assert!(
        !answered("routing_of_pattern", &registry)
            .routing_table
            .indices
            .is_empty()
    );
    assert_ne!(answered("nodes_and_blocks", &registry).nodes, nothing.nodes);
    assert_ne!(
        answered("nodes_and_blocks", &registry).blocks,
        nothing.blocks
    );
}

#[test]
fn a_named_index_keeps_its_metadata_and_the_version_but_no_other_part() {
    let registry = support::registry();
    let state = recorded(&registry);
    let names = ["logs".to_owned(), "gone".to_owned()];
    let both = Parts {
        metadata: true,
        routing_table: true,
        ..NOTHING
    };
    let answer = view(&state, both, Some(&names));
    assert_eq!(answer.metadata.version, state.metadata.version);
    assert_eq!(answer.metadata.indices.len(), 1);
    assert!(answer.metadata.indices.get("logs").is_some());
    assert_eq!(answer.routing_table.indices.len(), 1);
    assert_eq!(answer.routing_table.version, 0);
    assert!(answer.metadata.templates.is_empty());
    assert!(!answer.metadata.cluster_uuid_committed);
    assert!(answer.metadata.persistent_settings.0.is_empty());
    // Indices named without the metadata asked for keep none of it.
    let routing_only = Parts {
        routing_table: true,
        ..NOTHING
    };
    let answer = view(&state, routing_only, Some(&names));
    assert_eq!(answer.metadata.version, 0);
    assert!(answer.metadata.indices.is_empty());
}

#[test]
fn customs_are_kept_only_when_asked_for_and_the_graveyard_is_always_there() {
    let registry = support::registry();
    let mut state = recorded(&registry);
    let graveyard = Graveyard {
        tombstones: vec![Tombstone {
            index: Index {
                name: "old".to_owned(),
                uuid: "u".to_owned(),
            },
            delete_date_millis: 1,
        }],
    };
    state.customs.insert(
        "index-graveyard-as-state".to_owned(),
        Box::new(graveyard.clone()),
    );
    let kept = view(
        &state,
        Parts {
            customs: true,
            ..NOTHING
        },
        None,
    );
    assert_eq!(kept.customs, state.customs);
    let none = view(&state, NOTHING, None);
    assert!(none.customs.is_empty());
    assert_eq!(none.minimum_cluster_manager_nodes, -1);
    assert_eq!(none.metadata.customs.len(), 1);
    assert!(
        none.metadata.customs.get("index-graveyard").is_some(),
        "a new metadata builder holds an empty graveyard"
    );
}

#[test]
fn parts_resolve_indices_only_for_the_routing_table_and_metadata() {
    assert!(!NOTHING.resolves_indices());
    let others = Parts {
        nodes: true,
        blocks: true,
        customs: true,
        ..NOTHING
    };
    assert!(!others.resolves_indices());
    for parts in [
        Parts {
            routing_table: true,
            ..NOTHING
        },
        Parts {
            metadata: true,
            ..NOTHING
        },
    ] {
        assert!(parts.resolves_indices());
    }
}

#[test]
fn an_answer_writes_and_reads_back() {
    let registry = support::registry();
    let state = recorded(&registry);
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    for parts in [
        NOTHING,
        Parts {
            metadata: true,
            ..NOTHING
        },
    ] {
        let answer = view(&state, parts, None);
        let mut bytes = Vec::new();
        answer
            .write(&mut Output::new(&mut bytes, 1 << 20), &ctx)
            .unwrap();
        assert_eq!(ClusterState::from_bytes(&bytes, &ctx).unwrap(), answer);
    }
}
