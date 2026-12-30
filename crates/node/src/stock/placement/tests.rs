use oss_stock_cluster_state::{ClusterState, CustomRegistry, SettingValue, Settings, WireCtx};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::version::WireVersion;

use super::{AWARENESS, Placement, SENTINEL};

/// A recorded 3.10.0 state of the three-node set, with no awareness set.
#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded() -> ClusterState {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/three-nodes/state-20.bin");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs: CustomRegistry = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

fn placement(modes: &str, attributes: &str) -> Result<Placement, String> {
    Placement::parse(modes, attributes)
}

fn put(settings: &mut Settings, key: &str, value: SettingValue) {
    settings.0.insert(key.to_owned(), value);
}

fn string(value: &str) -> SettingValue {
    SettingValue::String(value.to_owned())
}

/// The recorded state with the awareness list set persistently to `list`.
fn guarded(list: &str) -> ClusterState {
    let mut state = recorded();
    put(
        &mut state.metadata.persistent_settings,
        AWARENESS,
        string(list),
    );
    state
}

/// Sets `settings` on the recorded state's first index.
fn first_index(state: &mut ClusterState, settings: &[(&str, &str)]) -> String {
    let name = state
        .metadata
        .indices
        .keys()
        .next()
        .expect("an index")
        .clone();
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(&name).unwrap().clone());
    for (key, value) in settings {
        put(&mut index.settings, key, string(value));
    }
    state.metadata.indices.insert_shared(name.clone(), index);
    name
}

/// A member that serves no mode: no role, no attribute.
fn node() -> DiscoveryNode {
    let ip = std::net::IpAddr::from([127, 0, 0, 1]);
    DiscoveryNode {
        name: "rust-1".to_owned(),
        id: "id".to_owned(),
        ephemeral_id: "eph".to_owned(),
        host_name: ip.to_string(),
        host_address: ip.to_string(),
        address: TransportAddress {
            ip,
            host: ip.to_string(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

#[test]
fn no_mode_announces_no_role_and_no_attribute() {
    let mut node = node();
    placement("", "zone:a").unwrap().announce(&mut node);
    assert!(node.roles.is_empty());
    assert!(node.attributes.is_empty());
}

#[test]
fn modes_announce_the_data_role_and_the_attributes() {
    let mut node = node();
    placement("hybrid, ebs", "zone:a")
        .unwrap()
        .announce(&mut node);
    assert_eq!(node.roles, [NodeRole::data()]);
    let attributes: Vec<(&str, &str)> = node
        .attributes
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(
        attributes,
        [
            ("zone", "a"),
            ("oss_storage_hybrid", "true"),
            ("oss_storage_ebs", "true"),
            ("oss_security_mirror", "true")
        ]
    );
}

#[test]
fn bad_modes_and_attributes_are_refused_by_name() {
    for (modes, attributes, named) in [
        ("hybrid,stock", "", "stock"),
        ("hybrid", "zone", "zone"),
        ("hybrid", ":a", "\"\""),
        ("hybrid", "shard_indexing_pressure_enabled:false", SENTINEL),
        ("hybrid", "oss_storage_x:true", "oss_storage_x"),
        ("hybrid", "zone:a,zone:b", "zone"),
    ] {
        let why = placement(modes, attributes).unwrap_err();
        assert!(why.contains(named), "{modes} / {attributes}: {why}");
    }
}

#[test]
fn a_member_with_modes_needs_the_attribute_in_the_awareness_list() {
    let p = placement("hybrid", "").unwrap();
    let why = p.check_join(&recorded()).unwrap_err();
    assert!(
        why.contains(SENTINEL) && why.contains("install.py"),
        "{why}"
    );
    let why = p.check_join(&guarded("zone")).unwrap_err();
    assert!(why.contains(SENTINEL), "{why}");
    p.check_join(&guarded("zone, shard_indexing_pressure_enabled"))
        .unwrap();
    let mut listed = recorded();
    put(
        &mut listed.metadata.persistent_settings,
        AWARENESS,
        SettingValue::List(vec!["zone".to_owned(), SENTINEL.to_owned()]),
    );
    p.check_join(&listed).unwrap();
    let mut transient = recorded();
    put(
        &mut transient.metadata.transient_settings,
        AWARENESS,
        string(SENTINEL),
    );
    p.check_join(&transient).unwrap();
    let mut overridden = guarded(SENTINEL);
    put(
        &mut overridden.metadata.transient_settings,
        AWARENESS,
        string("zone"),
    );
    assert!(p.check_join(&overridden).is_err(), "transient wins");
}

#[test]
fn an_unmarked_auto_expand_to_all_index_needs_the_exclude() {
    let p = placement("hybrid,ebs", "").unwrap();
    let mut state = guarded(SENTINEL);
    let name = first_index(&mut state, &[("index.auto_expand_replicas", "0-all")]);
    let why = p.check_join(&state).unwrap_err();
    assert!(why.contains(&name) && why.contains("install.py"), "{why}");
    first_index(
        &mut state,
        &[(
            "index.routing.allocation.exclude.oss_storage_hybrid",
            "true",
        )],
    );
    let why = p.check_join(&state).unwrap_err();
    assert!(why.contains("oss_storage_ebs"), "each served mode: {why}");
    first_index(
        &mut state,
        &[("index.routing.allocation.exclude.oss_storage_ebs", "true")],
    );
    p.check_join(&state).unwrap();

    let mut marked = guarded(SENTINEL);
    first_index(
        &mut marked,
        &[
            ("index.auto_expand_replicas", "0-all"),
            (
                "index.routing.allocation.require.oss_storage_hybrid",
                "true",
            ),
        ],
    );
    p.check_join(&marked).unwrap();

    let mut one_to_all = guarded(SENTINEL);
    first_index(&mut one_to_all, &[("index.auto_expand_replicas", "1-all")]);
    assert!(p.check_join(&one_to_all).is_err(), "any *-all");

    let mut bounded = guarded(SENTINEL);
    first_index(&mut bounded, &[("index.auto_expand_replicas", "0-1")]);
    p.check_join(&bounded).unwrap();
}

#[test]
fn a_member_with_no_mode_validates_every_state() {
    let p = placement("", "").unwrap();
    p.check_join(&recorded()).unwrap();
    let mut state = recorded();
    first_index(&mut state, &[("index.auto_expand_replicas", "0-all")]);
    p.check_join(&state).unwrap();
}

#[test]
fn the_node_keys_reach_the_members_description() {
    use crate::boot::persisted::node_settings::{Inputs, NodeSettings};
    let args: Vec<String> = [
        "serverless.node.transport_addr=127.0.0.1:9300",
        "discovery.seed_hosts=java-1",
        "serverless.node.stock_storage=hybrid",
        "serverless.node.attributes=zone:a",
        "serverless.node.store=fs",
        "serverless.node.fs_root=/tmp/member",
        "node.name=rust-1",
    ]
    .iter()
    .map(|a| format!("-E{a}"))
    .collect();
    let settings = NodeSettings::load(&Inputs {
        args: &args,
        env: Vec::new(),
        file: None,
        is_persisted: &|_| false,
        is_node_local: &|_| false,
    })
    .unwrap();
    let config = super::super::MemberConfig::read(&settings).unwrap();
    let local = config.local(config.bind);
    assert_eq!(local.roles, [NodeRole::data()]);
    assert!(
        local
            .attributes
            .contains(&("zone".to_owned(), "a".to_owned()))
    );
    assert!(
        local
            .attributes
            .contains(&("oss_storage_hybrid".to_owned(), "true".to_owned()))
    );
}

#[test]
fn an_exclude_counts_only_when_true_in_either_form() {
    let p = placement("hybrid", "").unwrap();
    let key = "index.routing.allocation.exclude.oss_storage_hybrid";
    let mut state = guarded(SENTINEL);
    first_index(
        &mut state,
        &[("index.auto_expand_replicas", "0-all"), (key, "false")],
    );
    assert!(p.check_join(&state).is_err(), "false is no exclude");
    let name = state.metadata.indices.keys().next().unwrap().clone();
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.metadata.indices.get(&name).unwrap().clone());
    put(
        &mut index.settings,
        key,
        SettingValue::List(vec!["true".to_owned()]),
    );
    state.metadata.indices.insert_shared(name, index);
    p.check_join(&state).unwrap();
}

#[test]
fn an_awareness_value_no_other_data_node_has_is_refused() {
    let p = placement("hybrid", "zone:a").unwrap();
    let why = p
        .check_join(&guarded("zone,shard_indexing_pressure_enabled"))
        .unwrap_err();
    assert!(why.contains("zone: a"), "{why}");
    // Not in the awareness list: any value.
    p.check_join(&guarded(SENTINEL)).unwrap();
    let mut state = guarded("zone,shard_indexing_pressure_enabled");
    let id = state.nodes.nodes.keys().next().unwrap().clone();
    let mut java = state.nodes.nodes.get(&id).unwrap().clone();
    java.attributes.push(("zone".to_owned(), "a".to_owned()));
    state.nodes.nodes.insert(id, java);
    p.check_join(&state).unwrap();
}

#[test]
fn a_member_holding_stock_shards_announces_the_sentinel_and_the_data_role() {
    let on = placement("", "zone:a").unwrap().with_stock_shards(true);
    let mut announced = node();
    on.announce(&mut announced);
    assert_eq!(announced.roles, vec![NodeRole::data()]);
    assert!(
        announced
            .attributes
            .contains(&(SENTINEL.to_owned(), "true".to_owned()))
    );
    assert!(
        announced
            .attributes
            .contains(&("zone".to_owned(), "a".to_owned()))
    );
    // No awareness list is asked for: stock copies may reach it.
    assert_eq!(on.check_join(&recorded()), Ok(()));
    let off = placement("", "").unwrap();
    let mut quiet = node();
    off.announce(&mut quiet);
    assert!(quiet.roles.is_empty() && quiet.attributes.is_empty());
}

#[test]
fn stock_shards_is_true_or_false() {
    use super::parse_stock_shards;
    assert_eq!(parse_stock_shards(None), Ok(None));
    assert_eq!(parse_stock_shards(Some("")), Ok(None));
    assert_eq!(parse_stock_shards(Some("false")), Ok(Some(false)));
    assert_eq!(parse_stock_shards(Some(" true ")), Ok(Some(true)));
    assert!(
        parse_stock_shards(Some("yes"))
            .unwrap_err()
            .contains("true or false")
    );
}

#[test]
fn a_member_holding_stock_shards_joins_a_cluster_that_rebalances() {
    let on = placement("", "").unwrap().with_stock_shards(true);
    let mut state = recorded();
    put(
        &mut state.metadata.persistent_settings,
        "cluster.routing.rebalance.enable",
        string("all"),
    );
    assert_eq!(on.check_join(&state), Ok(()));
}

#[test]
fn stock_shards_unset_is_on_where_a_member_names_a_copy_directory_and_serves_no_mode() {
    use super::resolve_stock_shards as resolve;
    for (set, mode, dir, on) in [
        (None, false, true, true),
        (None, false, false, false),
        (None, true, true, false),
        (None, true, false, false),
        (Some(true), true, false, true),
        (Some(true), false, false, true),
        (Some(false), false, true, false),
        (Some(false), true, true, false),
    ] {
        let (got, why) = resolve(set, mode, dir);
        assert_eq!(got, on, "{set:?} {mode} {dir}: {why}");
        assert!(!why.is_empty());
    }
}
