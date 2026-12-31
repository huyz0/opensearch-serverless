use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_wire::common::TimeValue;
use oss_transport::frame::VariableHeader;
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

use super::super::super::rest::health::compute::tests::recorded;
use super::*;

fn handler(state: Option<ClusterState>) -> GetSettings {
    let mode = Arc::new(Answering::default());
    let committed = Arc::new(Committed::default());
    if let Some(state) = state {
        mode.set(Unserved::Leading);
        committed.applied(Arc::new(state));
    }
    GetSettings { mode, committed }
}

/// `new GetSettingsRequest()` naming `indices`.
fn request(indices: &[&str]) -> GetSettingsRequest {
    GetSettingsRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        local: false,
        indices: indices.iter().map(|&i| i.to_owned()).collect(),
        // `fromOptions(false, true, true, true)`.
        options: IndicesOptions {
            options: 0b100,
            expand_wildcards: 0b11,
        },
        names: vec![],
        human_readable: false,
        include_defaults: false,
    }
}

fn ask(handler: &GetSettings, body: &[u8]) -> Result<Vec<(String, Settings)>, RemoteException> {
    let variable = VariableHeader::default();
    let request = Request {
        action: GET,
        variable: &variable,
        message: body,
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    handler.handle(&request, &mut Output::new(&mut bytes, 1 << 20))?;
    let mut input = Input::new(&bytes);
    let count = input.count(1, "test").unwrap();
    let answer = (0..count)
        .map(|_| {
            let name = input.string("test").unwrap();
            (name, Settings::read(&mut input).unwrap())
        })
        .collect();
    assert_eq!(input.count(1, "test").unwrap(), 0, "no defaults");
    input.finish("test").unwrap();
    Ok(answer)
}

fn body(r: &GetSettingsRequest) -> Vec<u8> {
    let mut bytes = Vec::new();
    r.write(&mut Output::new(&mut bytes, 1 << 16)).unwrap();
    bytes
}

fn get(
    state: ClusterState,
    r: &GetSettingsRequest,
) -> Result<Vec<(String, Settings)>, RemoteException> {
    ask(&handler(Some(state)), &body(r))
}

fn kind(e: &RemoteException) -> Option<ExceptionKind> {
    e.kind.clone()
}

#[test]
fn every_index_answers_with_its_settings_in_name_order() {
    let state = recorded(16);
    let answer = get(state.clone(), &request(&[])).unwrap();
    let names: Vec<&str> = answer.iter().map(|(n, _)| n.as_str()).collect();
    let mut want: Vec<&str> = state.metadata.indices.keys().map(String::as_str).collect();
    want.sort_unstable();
    assert_eq!(names, want);
    assert!(!names.is_empty());
    for (name, settings) in &answer {
        assert_eq!(
            settings,
            &state.metadata.indices.get(name).unwrap().settings,
            "{name}"
        );
    }
}

#[test]
fn names_keep_only_the_settings_they_match() {
    let mut r = request(&["ro-*"]);
    r.names = vec!["index.number_of_*".into(), "index.uuid".into()];
    let answer = get(recorded(16), &r).unwrap();
    assert!(!answer.is_empty());
    for (name, settings) in &answer {
        assert!(name.starts_with("ro-"));
        let keys: Vec<&str> = settings.0.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "index.number_of_replicas",
                "index.number_of_shards",
                "index.uuid"
            ],
            "{name}"
        );
    }
    r.names = vec!["index.no_such_*".into()];
    let none = get(recorded(16), &r).unwrap();
    assert!(
        none.iter().all(|(_, s)| s.0.is_empty()),
        "indices stay, empty"
    );
}

#[test]
fn defaults_and_readable_forms_are_refused_by_name() {
    let mut r = request(&[]);
    r.include_defaults = true;
    let e = get(recorded(16), &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(OPENSEARCH)));
    assert!(e.message.unwrap().contains("[include_defaults]"));
    let mut r = request(&[]);
    r.human_readable = true;
    let e = get(recorded(16), &r).unwrap_err();
    assert!(e.message.unwrap().contains("[human]"));
}

#[test]
fn resolution_errors_are_the_java_exceptions() {
    let mut r = request(&["missing"]);
    let e = get(recorded(16), &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(INDEX_NOT_FOUND)));
    assert_eq!(e.message.as_deref(), Some("no such index [missing]"));
    r.options.options |= 1;
    assert!(
        get(recorded(16), &r).unwrap().is_empty(),
        "ignore unavailable"
    );
    let e = get(recorded(16), &request(&["_bad"])).unwrap_err();
    assert_eq!(
        kind(&e),
        Some(ExceptionKind::OpenSearch(INVALID_INDEX_NAME))
    );
    let e = get(recorded(16), &request(&["<logs-{now/d}>"])).unwrap_err();
    assert_eq!(
        kind(&e),
        Some(ExceptionKind::OpenSearch(OPENSEARCH)),
        "date math named"
    );
}

fn metadata_read_block(id: i32) -> ClusterBlock {
    ClusterBlock {
        id,
        uuid: None,
        description: "index metadata (api)".into(),
        levels: vec![METADATA_READ, 3],
        retryable: false,
        disable_state_persistence: false,
        status: "FORBIDDEN".into(),
        allow_release_resources: false,
    }
}

#[test]
fn a_metadata_read_block_on_a_resolved_index_or_the_cluster_refuses() {
    let mut state = recorded(16);
    let name = state.metadata.indices.keys().next().unwrap().clone();
    let set = oss_stock_cluster_state::Set::from_vec(vec![metadata_read_block(9)]);
    state.blocks.indices.insert(name.clone(), set.clone());
    let e = get(state.clone(), &request(&[&name])).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(OPENSEARCH)));
    assert!(
        e.message
            .unwrap()
            .contains("[FORBIDDEN/9/index metadata (api)]")
    );
    let other = state
        .metadata
        .indices
        .keys()
        .find(|n| **n != name)
        .unwrap()
        .clone();
    assert!(
        get(state.clone(), &request(&[&other])).is_ok(),
        "only its own index"
    );
    let mut global = recorded(16);
    global.blocks.global = set;
    assert!(
        get(global, &request(&[&other])).is_err(),
        "a global block refuses all"
    );
    let mut write_only = recorded(16);
    let mut block = metadata_read_block(8);
    block.levels = vec![1];
    let set = oss_stock_cluster_state::Set::from_vec(vec![block]);
    write_only.blocks.global = set;
    assert!(
        get(write_only, &request(&[])).is_ok(),
        "a write block does not"
    );
}

#[test]
fn a_follower_refuses_for_a_retry_and_an_unreadable_request_is_illegal() {
    let e = ask(&handler(None), &body(&request(&[]))).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(9)), "NodeClosed");
    let e = ask(&handler(Some(recorded(16))), &[1, 2]).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::Jdk(6)));
}

#[test]
fn an_answer_past_the_frame_is_an_internal_error() {
    let state = recorded(16);
    let mut bytes = Vec::new();
    let e = answer(&state, &request(&[]), &mut Output::new(&mut bytes, 16)).unwrap_err();
    assert!(e.message.unwrap().contains("larger than a transport frame"));
}

#[test]
fn options_map_bit_for_bit() {
    let all = options(IndicesOptions {
        options: 0b11_1111,
        expand_wildcards: 0b111,
    });
    assert!(all.ignore_unavailable && all.ignore_aliases && all.allow_no_indices);
    assert!(!all.allow_aliases_to_multiple_indices);
    assert!(all.forbid_closed_indices && all.ignore_throttled);
    assert!(all.expand_open && all.expand_closed && all.expand_hidden);
    let none = options(IndicesOptions {
        options: 0,
        expand_wildcards: 0,
    });
    assert!(!none.ignore_unavailable && !none.ignore_aliases && !none.allow_no_indices);
    assert!(none.allow_aliases_to_multiple_indices);
    assert!(!none.forbid_closed_indices && !none.ignore_throttled);
    assert!(!none.expand_open && !none.expand_closed && !none.expand_hidden);
    assert!(none.include_data_streams && all.include_data_streams);
}

#[test]
fn a_closed_index_under_options_that_forbid_it_is_index_closed() {
    let mut state = recorded(16);
    let name = state.metadata.indices.keys().next().unwrap().clone();
    let mut closed = (**state.metadata.indices.get(&name).unwrap()).clone();
    closed.state = 1;
    state.metadata.indices.insert(name.clone(), Arc::new(closed));
    let mut r = request(&[&name]);
    r.options.options |= 1 << 4;
    let e = get(state.clone(), &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(INDEX_CLOSED)));
    assert_eq!(get(state, &request(&[&name])).unwrap().len(), 1, "allowed by default");
}
