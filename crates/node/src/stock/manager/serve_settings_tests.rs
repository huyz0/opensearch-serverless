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
    assert_eq!(e.index(), Some(&ExceptionIndex::named("missing")));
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
    assert_eq!(e.index(), Some(&ExceptionIndex::named("_bad")));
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

/// The resolver's options as a list of flags, in `Options`' order.
fn flags(o: &Options) -> [bool; 9] {
    [
        o.ignore_unavailable,
        o.ignore_aliases,
        o.allow_no_indices,
        !o.allow_aliases_to_multiple_indices,
        o.forbid_closed_indices,
        o.ignore_throttled,
        o.expand_open,
        o.expand_closed,
        o.expand_hidden,
    ]
}

#[test]
fn options_map_bit_for_bit() {
    let nothing = IndicesOptions {
        options: 0,
        expand_wildcards: 0,
    };
    let none = options(nothing, true);
    assert_eq!(flags(&none), [false; 9]);
    assert!(none.include_data_streams);
    assert!(!options(nothing, false).include_data_streams);
    for bit in 0..9u8 {
        let wire = if bit < 6 {
            IndicesOptions {
                options: 1 << bit,
                expand_wildcards: 0,
            }
        } else {
            IndicesOptions {
                options: 0,
                expand_wildcards: 1 << (bit - 6),
            }
        };
        let mut want = [false; 9];
        want[usize::from(bit)] = true;
        assert_eq!(flags(&options(wire, true)), want, "bit {bit}");
    }
}

#[test]
fn a_closed_index_under_options_that_forbid_it_is_index_closed() {
    let mut state = recorded(16);
    let name = state.metadata.indices.keys().next().unwrap().clone();
    let mut closed = (**state.metadata.indices.get(&name).unwrap()).clone();
    closed.state = 1;
    state
        .metadata
        .indices
        .insert(name.clone(), Arc::new(closed));
    let mut r = request(&[&name]);
    r.options.options |= 1 << 4;
    let e = get(state.clone(), &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(INDEX_CLOSED)));
    let set_on = e.index().expect("its index");
    let uuid = state
        .metadata
        .indices
        .get(&name)
        .unwrap()
        .settings
        .get("index.uuid");
    assert_eq!(
        (set_on.name.as_str(), Some(set_on.uuid.as_str())),
        (name.as_str(), uuid)
    );
    assert_eq!(
        get(state, &request(&[&name])).unwrap().len(),
        1,
        "allowed by default"
    );
}

fn alias(name: &str) -> oss_stock_cluster_state::metadata::alias::AliasMetadata {
    oss_stock_cluster_state::metadata::alias::AliasMetadata {
        alias: name.into(),
        filter: None,
        index_routing: None,
        search_routing: None,
        write_index: None,
        is_hidden: None,
    }
}

/// The recorded state with alias `both` on its first two indices.
fn aliased() -> (ClusterState, [String; 2]) {
    let mut state = recorded(16);
    let names: Vec<String> = state.metadata.indices.keys().take(2).cloned().collect();
    for name in &names {
        let mut index = (**state.metadata.indices.get(name).unwrap()).clone();
        index.aliases.insert("both".into(), alias("both"));
        state.metadata.indices.insert(name.clone(), Arc::new(index));
    }
    (state, [names[0].clone(), names[1].clone()])
}

#[test]
fn an_alias_answers_its_indices_and_one_forbidden_to_many_is_illegal() {
    let (state, mut names) = aliased();
    names.sort();
    let answer = get(state.clone(), &request(&["both"])).unwrap();
    let got: Vec<&str> = answer.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(got, [names[0].as_str(), names[1].as_str()]);
    let mut r = request(&["both"]);
    r.options.options |= 1 << 3;
    let e = get(state, &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::Jdk(6)));
    assert!(e.message.unwrap().contains("[both]"), "names the alias");
}

#[test]
fn a_data_stream_answers_its_backing_indices() {
    use oss_stock_cluster_state::customs::common::Index;
    use oss_stock_cluster_state::customs::data_streams::{DataStream, DataStreams};
    let mut state = recorded(16);
    let backing = state.metadata.indices.keys().next().unwrap().clone();
    let streams = DataStreams {
        data_streams: [(
            "events".to_owned(),
            DataStream {
                name: "events".into(),
                timestamp_field: "@timestamp".into(),
                indices: vec![Index {
                    name: backing.clone(),
                    uuid: "u".into(),
                }],
                generation: 1,
            },
        )]
        .into_iter()
        .collect(),
    };
    state
        .metadata
        .customs
        .insert("data_stream".to_owned(), Box::new(streams));
    let answer = get(state, &request(&["events"])).unwrap();
    assert_eq!(answer.len(), 1);
    assert_eq!(answer[0].0, backing);
}

#[test]
fn a_retryable_block_is_retried_on_a_later_state() {
    let mut state = recorded(16);
    let mut block = metadata_read_block(1);
    block.retryable = true;
    block.description = "state not recovered / initialized".into();
    state.blocks.global = oss_stock_cluster_state::Set::from_vec(vec![block]);
    let e = get(state, &request(&[])).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(9)), "NodeClosed");
    assert!(e.message.unwrap().contains("state not recovered"));
}

#[test]
fn resolution_and_blocks_fail_before_a_refusal_by_name() {
    let mut r = request(&["missing"]);
    r.include_defaults = true;
    r.human_readable = true;
    let e = get(recorded(16), &r).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(INDEX_NOT_FOUND)));
    let mut state = recorded(16);
    state.blocks.global = oss_stock_cluster_state::Set::from_vec(vec![metadata_read_block(9)]);
    let mut r = request(&[]);
    r.human_readable = true;
    let e = get(state, &r).unwrap_err();
    assert!(e.message.unwrap().contains("blocked by"));
}

#[test]
fn leading_without_a_state_or_a_state_without_leading_refuses_for_a_retry() {
    let mode = Arc::new(Answering::default());
    mode.set(Unserved::Leading);
    let no_state = GetSettings {
        mode,
        committed: Arc::new(Committed::default()),
    };
    let e = ask(&no_state, &body(&request(&[]))).unwrap_err();
    assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(9)));
    let committed = Arc::new(Committed::default());
    committed.applied(Arc::new(recorded(16)));
    for mode in [Unserved::NotFound, Unserved::HandingOn] {
        let answering = Arc::new(Answering::default());
        answering.set(mode);
        let follower = GetSettings {
            mode: answering,
            committed: Arc::clone(&committed),
        };
        let e = ask(&follower, &body(&request(&[]))).unwrap_err();
        assert_eq!(kind(&e), Some(ExceptionKind::OpenSearch(9)), "{mode:?}");
    }
}

#[test]
fn settings_past_the_frame_are_an_internal_error() {
    let state = recorded(16);
    let name = state.metadata.indices.keys().next().unwrap().clone();
    // The count, the name and the defaults fit; the settings do not.
    let room = name.len() + 4;
    let mut bytes = Vec::new();
    let e = answer(
        &state,
        &request(&[&name]),
        &mut Output::new(&mut bytes, room),
    )
    .unwrap_err();
    assert!(e.message.unwrap().contains("larger than a transport frame"));
    assert!(bytes.len() > name.len(), "the name was written first");
}

#[test]
fn the_state_settings_write_as_the_java_answer() {
    let text = include_str!("../../../../stock-wire/tests/fixtures/get-settings.txt");
    let hex = text
        .lines()
        .find_map(|l| l.strip_prefix("response\ttwo\t"))
        .unwrap();
    let recorded: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect();
    let mut input = Input::new(&recorded);
    let count = input.count(1, "test").unwrap();
    let read: Vec<(String, Settings)> = (0..count)
        .map(|_| {
            (
                input.string("test").unwrap(),
                Settings::read(&mut input).unwrap(),
            )
        })
        .collect();
    let entries: Vec<(&str, &Settings)> = read.iter().map(|(n, s)| (n.as_str(), s)).collect();
    let mut written = Vec::new();
    write_response(
        &mut Output::new(&mut written, 1 << 16),
        &entries,
        |s, out| {
            s.write(out)
                .map_err(|_| oss_stock_wire::Error::malformed("settings", "test"))
        },
    )
    .unwrap();
    assert_eq!(written, recorded);
}
