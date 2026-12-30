use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::customs::routing::Decommission;
use oss_stock_cluster_state::metadata::coordination::VotingConfigExclusion;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;
use oss_stock_cluster_state::{ClusterState, Map, Set, SettingValue, Settings};
use oss_stock_leader::{
    JoinRefusal, JoinTask, Priority, Queued, TaskFailure, TaskId, execute_joins, validate_join,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::version::WireVersion;

use crate::rounds::{manager, node, with_nodes};

fn led() -> ClusterState {
    let mut data = node("d", "d-eph", false);
    data.address.port = 9301;
    let mut state = with_nodes(9, &[manager("a"), data]);
    state.nodes.cluster_manager = Some("a".to_owned());
    state
}

fn joins(nodes: &[DiscoveryNode]) -> Vec<Queued<JoinTask>> {
    nodes
        .iter()
        .enumerate()
        .map(|(i, node)| Queued {
            id: TaskId(i as u64),
            source: format!("node-join[{}]", node.id),
            priority: Priority::Urgent,
            submitted_ms: 0,
            timeout_ms: None,
            task: JoinTask {
                node: node.clone(),
                reason: "join existing leader".to_owned(),
            },
        })
        .collect()
}

fn refused(text: &str) -> Result<(), TaskFailure> {
    Err(TaskFailure::Exception {
        exception: "IllegalStateException",
        message: text.to_owned(),
    })
}

/// `index.version.created` as the Java writes it: the masked id.
fn created(id: u32) -> String {
    WireVersion::from_id(id).wire_id().to_string()
}

fn message(result: Result<(), JoinRefusal>) -> Result<(), String> {
    result.map_err(|r| r.message)
}

fn at(id: &str, version: u32, address_port: i32) -> DiscoveryNode {
    let mut node = node(id, &format!("{id}-eph"), false);
    node.version = WireVersion::from_id(version);
    node.address.port = address_port;
    node
}

fn index(name: &str, created: Option<String>) -> IndexMetadata {
    let mut settings = Settings::default();
    settings.0.insert(
        "index.uuid".into(),
        SettingValue::String(format!("{name}-uuid")),
    );
    if let Some(created) = created {
        settings.0.insert(
            "index.version.created".into(),
            SettingValue::String(created),
        );
    }
    IndexMetadata {
        name: name.into(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings,
        mappings: Map::new(),
        aliases: Map::new(),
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

#[test]
fn a_node_not_leading_fails_every_join() {
    let mut state = led();
    state.nodes.cluster_manager = Some("other".to_owned());
    let result = execute_joins(
        &state,
        "a",
        &joins(&[at("e", 3_100_099, 1), at("f", 3_100_099, 2)]),
    );
    assert_eq!(result.state, None);
    assert_eq!(
        result.outcomes,
        vec![Err(TaskFailure::NotClusterManager); 2]
    );
}

#[test]
fn new_nodes_are_added_and_known_ones_succeed_as_they_are() {
    let state = led();
    let fresh = at("e", 3_100_099, 1);
    let known = state.nodes.nodes.get(&"d".to_owned()).unwrap().clone();
    let result = execute_joins(&state, "a", &joins(&[known.clone(), fresh.clone(), fresh]));
    assert_eq!(result.outcomes, vec![Ok(()), Ok(()), Ok(())]);
    let next = result.state.unwrap();
    assert!(!next.routing_changed && !next.metadata_changed);
    let ids: Vec<_> = next
        .state
        .nodes
        .nodes
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(ids, ["a", "d", "e"]);
}

#[test]
fn a_batch_that_adds_nothing_still_publishes_so_the_joiner_finishes_its_join() {
    let state = led();
    let known = state.nodes.nodes.get(&"d".to_owned()).unwrap().clone();
    let result = execute_joins(&state, "a", &joins(&[known]));
    assert_eq!(result.outcomes, vec![Ok(())]);
    let next = result.state.unwrap();
    assert_eq!(next.state, state);
    assert!(!next.routing_changed && !next.metadata_changed);
    // Every join refused: still a publication.
    let result = execute_joins(&state, "a", &joins(&[at("old", 2_190_099, 1)]));
    assert!(result.outcomes[0].is_err());
    assert_eq!(result.state.unwrap().state, state);
}

#[test]
fn a_known_node_with_new_roles_is_replaced() {
    let state = led();
    let mut promoted = state.nodes.nodes.get(&"d".to_owned()).unwrap().clone();
    promoted.roles = manager("x").roles;
    let next = execute_joins(&state, "a", &joins(&[promoted.clone()]))
        .state
        .unwrap();
    assert_eq!(next.state.nodes.nodes.get(&"d".to_owned()), Some(&promoted));
}

#[test]
fn a_node_at_another_version_is_refused_in_the_java_words() {
    let state = led();
    let result = execute_joins(&state, "a", &joins(&[at("old", 2_190_099, 1)]));
    assert_eq!(
        result.outcomes,
        vec![refused(
            "node version [2.19.0] is not supported. All nodes in the cluster are of a higher major [3]."
        )]
    );
    // Before the state is recovered the major barrier is not enforced.
    let mut unrecovered = led();
    unrecovered.blocks.global = Set::from_vec(vec![ClusterBlock {
        id: 1,
        uuid: None,
        description: "state not recovered / initialized".to_owned(),
        retryable: true,
        disable_state_persistence: true,
        levels: Vec::new(),
        status: "SERVICE_UNAVAILABLE".to_owned(),
        allow_release_resources: false,
    }]);
    let result = execute_joins(
        &unrecovered,
        "a",
        &joins(&[at("old", 2_190_099, 1), at("new", 3_110_099, 2)]),
    );
    assert_eq!(
        result.outcomes,
        vec![
            refused(
                "node version [2.19.0] is not supported. The cluster contains nodes with version [3.10.0], which is incompatible."
            ),
            refused(
                "node version [3.11.0] is not supported. The cluster contains nodes with version [3.10.0], which is incompatible."
            ),
        ]
    );
}

#[test]
fn a_cluster_with_an_older_node_refuses_a_newer_one_on_the_minimum() {
    let mut state = led();
    state
        .nodes
        .nodes
        .insert("z".to_owned(), at("z", 3_090_099, 9));
    // The highest is 3.10.0, which the joiner matches; the lowest is not.
    let result = execute_joins(&state, "a", &joins(&[at("n", 3_100_099, 1)]));
    assert_eq!(
        result.outcomes,
        vec![refused(
            "node version [3.10.0] is not supported.The cluster contains nodes with version [3.9.0], which is incompatible."
        )]
    );
}

#[test]
fn indices_must_be_readable_by_the_joining_node() {
    let joiner = at("e", 3_100_099, 1);
    let with = |name: &str, version: Option<String>| {
        let mut state = led();
        state
            .metadata
            .indices
            .insert_shared(name.to_owned(), index(name, version));
        message(validate_join(&joiner, &state))
    };
    // As a Java manager wrote them: 3.3.0 and 3.10.0, masked.
    assert_eq!(with("logs", Some("137247827".to_owned())), Ok(()));
    assert_eq!(with("ok", Some(created(3_100_099))), Ok(()));
    assert_eq!(with("v2", Some(created(2_000_099))), Ok(()));
    assert_eq!(
        with("future", Some(created(3_110_099))),
        Err(
            "index [future/future-uuid] version not supported: 3.11.0 the node version is: 3.10.0"
                .to_owned()
        )
    );
    assert_eq!(
        with("ancient", Some(created(1_000_099))),
        Err("index [ancient/ancient-uuid] version not supported: 1.0.0 minimum compatible index version is: 2.0.0".to_owned())
    );
    assert_eq!(
        with("bare", None),
        Err("index [bare/bare-uuid] has no readable [index.version.created]".to_owned())
    );
}

#[test]
fn a_node_with_a_decommissioned_attribute_is_refused_while_decommissioning() {
    let mut zoned = at("e", 3_100_099, 1);
    zoned.attributes.push(("zone".to_owned(), "z1".to_owned()));
    let statuses = [
        ("in_progress", false),
        ("successful", false),
        ("draining", false),
        ("failed", true),
        ("init", true),
    ];
    for (status, ok) in statuses {
        let mut state = led();
        let decommission = Decommission {
            attribute: "zone".to_owned(),
            value: "z1".to_owned(),
            status: status.to_owned(),
            request_id: "r".to_owned(),
        };
        state
            .metadata
            .customs
            .insert("decommissionedAttribute".to_owned(), Box::new(decommission));
        let result = validate_join(&zoned, &state);
        assert_eq!(result.is_ok(), ok, "{status}");
        if let Err(refusal) = result {
            assert_eq!(refusal.exception, "NodeDecommissionedException");
            assert!(refusal.message.ends_with(&format!(
                "has decommissioned attribute [DecommissionAttribute{{attributeName='zone', attributeValue='z1'}}] with current status of decommissioning [{status}]"
            )), "{}", refusal.message);
        }
        // A node elsewhere joins.
        assert_eq!(validate_join(&at("f", 3_100_099, 2), &state), Ok(()));
        let mut other_zone = at("g", 3_100_099, 3);
        other_zone
            .attributes
            .push(("zone".to_owned(), "z2".to_owned()));
        assert_eq!(validate_join(&other_zone, &state), Ok(()));
        // A node already in the cluster rejoins as it is, unvalidated.
        state.nodes.nodes.insert(zoned.id.clone(), zoned.clone());
        let result = execute_joins(&state, "a", &joins(std::slice::from_ref(&zoned)));
        assert_eq!(result.outcomes, vec![Ok(())]);
    }
}

fn with_attributes(id: &str, port: i32, keys: &[&str]) -> DiscoveryNode {
    let mut node = at(id, 3_100_099, port);
    for key in keys {
        node.attributes.push(((*key).to_owned(), "repo".to_owned()));
    }
    node
}

#[test]
fn remote_store_and_remote_publication_nodes_are_refused() {
    let refused_sets: [&[&str]; 3] = [
        &[
            "remote_store.state.repository",
            "remote_store.segment.repository",
        ],
        &[
            "remote_publication.state.repository",
            "remote_publication.routing_table.repository",
        ],
        &[
            "remote_store.state.repository",
            "remote_publication.routing_table.repository",
        ],
    ];
    for keys in refused_sets {
        let text = message(validate_join(&with_attributes("r", 1, keys), &led())).unwrap_err();
        assert!(text.ends_with("is a remote-store or remote-publication node, which a Rust cluster manager does not lead"), "{text}");
    }
    // One repository alone makes no remote node, as for the Java.
    for key in [
        "remote_store.segment.repository",
        "remote_store.state.repository",
        "remote_store.repository.r.type",
    ] {
        assert_eq!(
            validate_join(&with_attributes("p", 2, &[key]), &led()),
            Ok(()),
            "{key}"
        );
    }
    // A cluster that holds a remote node takes no join.
    let mut state = led();
    let remote = with_attributes("r", 3, refused_sets[0]);
    state.nodes.nodes.insert(remote.id.clone(), remote);
    let text = message(validate_join(&at("e", 3_100_099, 1), &state)).unwrap_err();
    assert!(
        text.starts_with("the cluster holds the remote-store or remote-publication node {r}"),
        "{text}"
    );
}

fn argument(outcome: &Result<(), TaskFailure>) -> &str {
    match outcome {
        Err(TaskFailure::Exception {
            exception: "IllegalArgumentException",
            message,
        }) => message,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_node_clashing_by_address_or_id_is_refused() {
    let state = led();
    let mut same_address = at("e", 3_100_099, 0);
    same_address.address = state
        .nodes
        .nodes
        .get(&"d".to_owned())
        .unwrap()
        .address
        .clone();
    let mut restarted = node("d", "d-new", false);
    restarted.address.port = 9301;
    let result = execute_joins(&state, "a", &joins(&[same_address, restarted]));
    assert_eq!(result.state.unwrap().state, state);
    let first = argument(&result.outcomes[0]);
    assert!(
        first.starts_with("can't add node {e}{e}{e-eph}") && first.ends_with("with same address"),
        "{first}"
    );
    assert!(
        argument(&result.outcomes[1])
            .ends_with("with the same id but is a different node instance")
    );
}

#[test]
fn a_node_clashing_with_one_added_earlier_in_the_batch_is_refused() {
    let state = led();
    let first = at("e", 3_100_099, 1);
    let same_address = at("f", 3_100_099, 1);
    let mut same_id = node("e", "e-other", false);
    same_id.address.port = 2;
    let fine = at("g", 3_100_099, 3);
    let result = execute_joins(&state, "a", &joins(&[first, same_address, same_id, fine]));
    assert_eq!(result.outcomes[0], Ok(()));
    assert!(argument(&result.outcomes[1]).ends_with("with same address"));
    assert!(
        argument(&result.outcomes[2])
            .ends_with("with the same id but is a different node instance")
    );
    assert_eq!(result.outcomes[3], Ok(()));
    let ids: Vec<_> = result
        .state
        .unwrap()
        .state
        .nodes
        .nodes
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(ids, ["a", "d", "e", "g"]);
}

#[test]
fn a_joining_manager_fills_in_the_id_of_the_exclusion_naming_it() {
    let mut state = led();
    let exclusion = |id: &str, name: &str| VotingConfigExclusion {
        node_id: id.to_owned(),
        node_name: name.to_owned(),
    };
    state.metadata.coordination.exclusions = Set::from_vec(vec![
        exclusion("_absent_", "m"),
        exclusion("_absent_", "dn"),
        exclusion("x", "other"),
    ]);
    let mut eligible = manager("m1");
    eligible.name = "m".to_owned();
    eligible.address.port = 7;
    let mut later = manager("m2");
    later.name = "m".to_owned();
    later.address.port = 8;
    let mut data = at("dn", 3_100_099, 9);
    data.name = "dn".to_owned();
    let next = execute_joins(&state, "a", &joins(&[eligible, later, data]))
        .state
        .unwrap();
    assert!(next.metadata_changed);
    // The last eligible node of the name wins, as the Java's map put does.
    assert_eq!(
        next.state.metadata.coordination.exclusions,
        Set::from_vec(vec![
            exclusion("m2", "m"),
            exclusion("_absent_", "dn"),
            exclusion("x", "other")
        ])
    );
    // A data node alone changes no exclusion.
    let mut data = at("dn2", 3_100_099, 10);
    data.name = "dn".to_owned();
    let next = execute_joins(&state, "a", &joins(&[data])).state.unwrap();
    assert!(!next.metadata_changed);
}
