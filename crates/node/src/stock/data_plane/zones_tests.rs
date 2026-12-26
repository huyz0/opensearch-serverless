use oss_stock_cluster_state::SettingValue;

use super::super::support::test_state;
use super::*;

/// The test state with one Rust node serving ebs in each of `zones`
/// (by `attribute`), a Rust node in zone `z` not serving ebs, and a Java
/// node serving ebs in zone `j`.
fn with_ebs(attribute: &str, zones: &[Option<&str>]) -> ClusterState {
    let mut state = test_state(20, "rust-1", &[]);
    let mut like = state.nodes.nodes.get("rust-1").unwrap().clone();
    // The recorded node is a Java one: as a Rust node, it has no sentinel.
    like.attributes.retain(|(k, _)| k != SENTINEL);
    let ebs = (format!("{STORAGE_PREFIX}ebs"), "true".to_owned());
    for (at, zone) in zones.iter().enumerate() {
        let mut node = like.clone();
        node.id = format!("rust-{at}-ebs");
        node.attributes.push(ebs.clone());
        if let Some(zone) = zone {
            node.attributes.push((attribute.into(), (*zone).into()));
        }
        state.nodes.nodes.insert(node.id.clone(), node);
    }
    let mut other = like.clone();
    other.id = "rust-other".into();
    other.attributes.push((attribute.into(), "z".into()));
    state.nodes.nodes.insert(other.id.clone(), other);
    let mut java = like;
    java.id = "java-ebs".into();
    java.attributes.push(ebs);
    java.attributes.push((SENTINEL.into(), "true".into()));
    java.attributes.push((attribute.into(), "j".into()));
    state.nodes.nodes.insert(java.id.clone(), java);
    state
}

fn aware(state: &mut ClusterState, list: &str) {
    state
        .metadata
        .persistent_settings
        .0
        .insert(AWARENESS.to_owned(), SettingValue::String(list.to_owned()));
}

#[test]
fn ebs_refuses_fewer_than_three_zones_naming_them() {
    let why = ebs_refusal(&with_ebs("zone", &[Some("a"), Some("b"), Some("a")]));
    assert!(why.contains("at least 3 zones"), "{why}");
    assert!(why.contains("found 2 [a, b];"), "{why}");
    assert!(why.contains("no quorum log"), "{why}");
    let why = ebs_refusal(&with_ebs("zone", &[Some("a"), Some(" "), None]));
    assert!(why.contains("found 1 [a], 2 with no zone"), "{why}");
    let why = ebs_refusal(&with_ebs("zone", &[]));
    assert!(why.contains("found 0 []"), "{why}");
    // Three zones pass the zone check; the member still runs no quorum log.
    let three = with_ebs("zone", &[Some("a"), Some("b"), Some("c")]);
    assert_eq!(zone_shortfall(&three), None);
    assert!(ebs_refusal(&three).contains("no quorum log"));
}

#[test]
fn the_zone_is_the_first_awareness_attribute_but_the_sentinel() {
    let mut state = with_ebs("az", &[Some("a"), Some("b"), Some("c")]);
    // Unset, the zone is `zone`, which these nodes do not carry.
    let why = zone_shortfall(&state).unwrap();
    assert!(
        why.contains("[zone]") && why.contains("3 with no zone"),
        "{why}"
    );
    aware(&mut state, SENTINEL);
    assert!(zone_shortfall(&state).unwrap().contains("[zone]"));
    aware(&mut state, &format!("{SENTINEL}, az"));
    assert_eq!(zone_shortfall(&state), None);
    // Transient wins over persistent.
    state.metadata.transient_settings.0.insert(
        AWARENESS.to_owned(),
        SettingValue::String("rack".to_owned()),
    );
    let why = zone_shortfall(&state).unwrap();
    assert!(
        why.contains("[rack]") && why.contains("rack:<zone>"),
        "{why}"
    );
}

// docs/specs/stock-ebs AC-10
#[test]
fn a_member_running_the_quorum_log_refuses_ebs_only_when_awareness_names_another_attribute() {
    let mut state = with_ebs("zone", &[Some("a")]);
    assert_eq!(attribute_refusal(&state), None, "unset: `zone`");
    aware(&mut state, &format!("{SENTINEL},zone"));
    assert_eq!(attribute_refusal(&state), None);
    aware(&mut state, &format!("{SENTINEL},rack"));
    let why = attribute_refusal(&state).unwrap();
    assert!(why.contains("[zone]") && why.contains("[rack]"), "{why}");
}
