use std::sync::Arc;

use oss_stock_cluster_state::Set;
use oss_stock_cluster_state::SettingValue;
use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::exception::ExceptionKind;
use oss_transport::stream::Output;

use super::super::super::rest::health::compute::tests::recorded;
use super::*;

const NOW: i64 = 1_700_000_000_000;

fn request(names: &[&str]) -> DeleteIndexRequest {
    DeleteIndexRequest::new(names.iter().map(|&n| n.to_owned()).collect())
}

fn ready(
    state: &ClusterState,
    request: &DeleteIndexRequest,
) -> Result<Option<(AdminOp, AdminTimeouts)>, RemoteException> {
    let mut body = Vec::new();
    request.write(&mut Output::new(&mut body, 1 << 16)).unwrap();
    prepare(state, &body, NOW)
}

/// The recorded state's index names, sorted.
fn names(state: &ClusterState) -> Vec<String> {
    let mut names: Vec<String> = state.metadata.indices.keys().cloned().collect();
    names.sort_unstable();
    names
}

fn set_requires_name(state: &mut ClusterState, persistent: Option<&str>, transient: Option<&str>) {
    let meta = &mut state.metadata;
    for (settings, value) in [
        (&mut meta.persistent_settings, persistent),
        (&mut meta.transient_settings, transient),
    ] {
        if let Some(value) = value {
            settings
                .0
                .insert(REQUIRES_NAME.into(), SettingValue::String(value.to_owned()));
        }
    }
}

fn block(id: i32, level: i32, allow_release: bool, retryable: bool) -> Set<ClusterBlock> {
    Set::from_vec(vec![ClusterBlock {
        id,
        uuid: None,
        description: "why".into(),
        levels: vec![level],
        retryable,
        disable_state_persistence: false,
        status: "FORBIDDEN".into(),
        allow_release_resources: allow_release,
    }])
}

#[test]
fn named_indices_become_a_task_with_their_uuids_and_time_outs() {
    let state = recorded(16);
    let name = names(&state)[0].clone();
    let (op, timeouts) = ready(&state, &request(&[&name])).unwrap().unwrap();
    let settings = &state.metadata.indices.get(&name).unwrap().settings;
    let uuid = settings.get("index.uuid").unwrap().to_owned();
    assert_eq!(op, AdminOp::delete(vec![Index { name, uuid }], NOW));
    let thirty = AdminTimeouts {
        queue_ms: Some(30_000),
        ack_ms: 30_000,
    };
    assert_eq!(timeouts, thirty);
}

#[test]
fn time_outs_below_zero_wait_in_the_queue_for_ever_and_for_no_ack() {
    let state = recorded(16);
    let name = names(&state)[0].clone();
    let with = |manager, ack| {
        let request = DeleteIndexRequest {
            cluster_manager_timeout: TimeValue::millis(manager),
            timeout: TimeValue::millis(ack),
            ..request(&[&name])
        };
        let (_, timeouts) = ready(&state, &request).unwrap().unwrap();
        (timeouts.queue_ms, timeouts.ack_ms)
    };
    assert_eq!(with(-1, -1), (None, 0));
    assert_eq!(with(0, 0), (Some(0), 0));
    assert_eq!(with(7, 9), (Some(7), 9));
}

#[test]
fn a_wildcard_deletes_every_match_and_none_is_no_task() {
    let state = recorded(16);
    let Some((AdminOp::Delete { indices, .. }, _)) = ready(&state, &request(&["*"])).unwrap()
    else {
        panic!("every index");
    };
    let got: Vec<&str> = indices.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(got, names(&state));
    assert_eq!(ready(&state, &request(&["none-*"])).unwrap(), None);
}

#[test]
fn a_missing_index_and_an_unreadable_request_are_java_s_exceptions() {
    let state = recorded(16);
    let e = ready(&state, &request(&["missing"])).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(16)));
    assert_eq!(e.index().unwrap().name, "missing");
    let ignoring = DeleteIndexRequest {
        options: IndicesOptions {
            options: 0b1111,
            expand_wildcards: 0b11,
        },
        ..request(&["missing"])
    };
    assert_eq!(ready(&state, &ignoring).unwrap(), None);
    let e = prepare(&state, &[1, 2], NOW).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::Jdk(6)));
    assert!(e.message.unwrap().contains("unreadable delete index"));
}

#[test]
fn a_request_naming_no_index_is_refused_whatever_the_settings() {
    let e = ready(&recorded(16), &request(&[])).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::Jdk(6)));
    assert_eq!(
        e.message.as_deref(),
        Some("Validation Failed: 1: index / indices is missing;")
    );
}

#[test]
fn a_closed_index_is_deleted_and_a_hidden_one_is_not_matched_by_a_wildcard() {
    let mut state = recorded(16);
    let all = names(&state);
    let (closed, hidden) = (all[0].clone(), all[1].clone());
    let mut index = (**state.metadata.indices.get(&closed).unwrap()).clone();
    index.state = 1;
    state
        .metadata
        .indices
        .insert(closed.clone(), Arc::new(index));
    let mut index = (**state.metadata.indices.get(&hidden).unwrap()).clone();
    index
        .settings
        .0
        .insert("index.hidden".into(), SettingValue::String("true".into()));
    state
        .metadata
        .indices
        .insert(hidden.clone(), Arc::new(index));
    let Some((AdminOp::Delete { indices, .. }, _)) = ready(&state, &request(&["*"])).unwrap()
    else {
        panic!("a task");
    };
    let got: Vec<&str> = indices.iter().map(|i| i.name.as_str()).collect();
    assert!(got.contains(&closed.as_str()), "{got:?}");
    assert!(!got.contains(&hidden.as_str()), "{got:?}");
    assert!(
        ready(&state, &request(&[&hidden])).unwrap().is_some(),
        "by name"
    );
}

#[test]
fn a_name_is_required_only_when_the_cluster_settings_say_so() {
    let mut state = recorded(16);
    let name = names(&state)[0].clone();
    set_requires_name(&mut state, Some("true"), None);
    for wild in [&["*"][..], &["_all"], &[&name, "a*"]] {
        let e = ready(&state, &request(wild)).unwrap_err();
        assert_eq!(e.kind, Some(ExceptionKind::Jdk(6)), "{wild:?}");
        assert_eq!(
            e.message.as_deref(),
            Some("Wildcard expressions or all indices are not allowed")
        );
    }
    assert!(ready(&state, &request(&[&name])).unwrap().is_some());
    set_requires_name(&mut state, None, Some("false"));
    assert!(
        ready(&state, &request(&["*"])).unwrap().is_some(),
        "the transient setting wins"
    );
}

#[test]
fn a_metadata_write_block_refuses_unless_it_lets_resources_go() {
    let clean = recorded(16);
    let name = names(&clean)[0].clone();
    let other = names(&clean)[1].clone();
    let on_index = |set| {
        let mut state = clean.clone();
        state.blocks.indices.insert(name.clone(), set);
        state
    };
    let read_only = on_index(block(5, METADATA_WRITE, false, false));
    let e = ready(&read_only, &request(&[&name])).unwrap_err();
    assert!(e.message.unwrap().contains("[FORBIDDEN/5/why]"));
    assert!(ready(&read_only, &request(&[&other])).unwrap().is_some());
    let flood = on_index(block(12, METADATA_WRITE, true, false));
    assert!(ready(&flood, &request(&[&name])).unwrap().is_some());
    let reads = on_index(block(9, 2, false, false));
    assert!(ready(&reads, &request(&[&name])).unwrap().is_some());
    let mut global = clean.clone();
    global.blocks.global = block(1, METADATA_WRITE, false, true);
    let e = ready(&global, &request(&[&name])).unwrap_err();
    assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(9)), "retried later");
    global
        .blocks
        .indices
        .insert(name.clone(), block(5, METADATA_WRITE, false, false));
    let e = ready(&global, &request(&[&name])).unwrap_err();
    assert!(
        e.message.unwrap().contains("[FORBIDDEN/5/why]"),
        "one that is not retryable refuses"
    );
}
