use oss_stock_wire::common::TimeValue;
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::exception::ExceptionKind;
use oss_transport::frame::VariableHeader;
use oss_transport::stream::TaskId;

use super::super::super::rest::health::compute::tests::recorded;
use super::*;

fn handler(state: Option<ClusterState>) -> StateRead {
    let mode = Arc::new(Answering::default());
    let committed = Arc::new(Committed::default());
    if let Some(state) = state {
        mode.set(Unserved::Leading);
        committed.applied(Arc::new(state));
    }
    StateRead {
        mode,
        committed,
        customs: oss_stock_cluster_state::customs::registry(),
    }
}

/// `new ClusterStateRequest().clear()` naming `indices`.
fn request(indices: &[&str]) -> ClusterStateRequest {
    ClusterStateRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: TimeValue {
            duration: 30,
            unit: 3,
        },
        local: false,
        routing_table: false,
        nodes: false,
        metadata: false,
        blocks: false,
        customs: false,
        indices: indices.iter().map(|&i| i.to_owned()).collect(),
        // `IndicesOptions.lenientExpandOpen()`.
        options: IndicesOptions {
            options: 0b101,
            expand_wildcards: 0b1,
        },
        wait_for_timeout: TimeValue {
            duration: 1,
            unit: 4,
        },
        wait_for_metadata_version: None,
    }
}

fn body(r: &ClusterStateRequest) -> Vec<u8> {
    let mut bytes = Vec::new();
    r.write(&mut Output::new(&mut bytes, 1 << 16)).unwrap();
    bytes
}

fn ask_in(handler: &StateRead, body: &[u8], limit: usize) -> Result<ClusterState, RemoteException> {
    let variable = VariableHeader::default();
    let request = Request {
        action: ACTION,
        variable: &variable,
        message: body,
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    handler.handle(&request, &mut Output::new(&mut bytes, limit))?;
    let ctx = WireCtx::new(WireVersion::SHELL, &handler.customs).unwrap();
    let mut input = Input::new(&bytes);
    let name = input.string("test").unwrap();
    assert!(input.bool("test").unwrap(), "a state is answered");
    let state = ClusterState::read(&mut input, &ctx).unwrap();
    assert_eq!(state.cluster_name, name);
    assert!(!input.bool("test").unwrap(), "no wait ran out");
    input.finish("test").unwrap();
    Ok(state)
}

fn get(state: ClusterState, r: &ClusterStateRequest) -> Result<ClusterState, RemoteException> {
    ask_in(&handler(Some(state)), &body(r), 1 << 22)
}

fn opensearch_id(e: &RemoteException) -> Option<i32> {
    match e.kind {
        Some(ExceptionKind::OpenSearch(id)) => Some(id),
        _ => None,
    }
}

#[test]
fn a_leader_answers_the_parts_asked_for() {
    let state = recorded(16);
    let everything = ClusterStateRequest {
        routing_table: true,
        nodes: true,
        metadata: true,
        blocks: true,
        customs: true,
        ..request(&[])
    };
    assert_eq!(get(state.clone(), &everything).unwrap().metadata, state.metadata);
    let answer = get(state.clone(), &everything).unwrap();
    assert_eq!(answer.routing_table, state.routing_table);
    assert_eq!(answer.nodes, state.nodes);
    assert_eq!(answer.version, state.version);
    assert_eq!(answer.state_uuid, state.state_uuid);
    let nothing = get(state.clone(), &request(&[])).unwrap();
    assert!(nothing.nodes.nodes.is_empty());
    assert!(nothing.metadata.indices.is_empty());
    assert_eq!(nothing.metadata.cluster_uuid, state.metadata.cluster_uuid);
}

#[test]
fn named_indices_keep_only_their_own_metadata_and_routing() {
    let state = recorded(16);
    let r = ClusterStateRequest {
        metadata: true,
        routing_table: true,
        ..request(&["logs"])
    };
    let answer = get(state.clone(), &r).unwrap();
    let names: Vec<&String> = answer.metadata.indices.keys().collect();
    assert_eq!(names, vec!["logs"]);
    assert_eq!(answer.routing_table.indices.len(), 1);
    assert_eq!(answer.metadata.version, state.metadata.version);
}

#[test]
fn names_resolve_only_for_the_routing_table_or_the_metadata() {
    let strict = IndicesOptions {
        options: 0b100,
        expand_wildcards: 0b1,
    };
    let nodes = ClusterStateRequest {
        nodes: true,
        options: strict,
        ..request(&["missing"])
    };
    assert!(!get(recorded(16), &nodes).unwrap().nodes.nodes.is_empty());
    for r in [
        ClusterStateRequest {
            metadata: true,
            ..nodes.clone()
        },
        ClusterStateRequest {
            routing_table: true,
            ..nodes.clone()
        },
    ] {
        let refused = get(recorded(16), &r).unwrap_err();
        assert_eq!(opensearch_id(&refused), Some(16), "IndexNotFoundException");
    }
}

#[test]
fn a_wait_for_a_version_the_state_has_is_answered_and_a_later_one_refused() {
    let state = recorded(16);
    let version = state.metadata.version;
    let waits = |v: i64| ClusterStateRequest {
        metadata: true,
        wait_for_metadata_version: Some(v),
        ..request(&[])
    };
    assert!(get(state.clone(), &waits(version)).is_ok());
    let refused = get(state, &waits(version + 1)).unwrap_err();
    assert_eq!(opensearch_id(&refused), Some(68));
    let message = refused.message.unwrap();
    assert!(message.contains(&format!("[{}]", version + 1)), "{message}");
    assert!(message.contains(ACTION), "{message}");
}

#[test]
fn a_node_that_does_not_lead_is_closed_to_the_sender() {
    for handler in [handler(None), {
        let h = handler(Some(recorded(16)));
        h.mode.set(Unserved::HandingOn);
        h
    }] {
        let refused = ask_in(&handler, &body(&request(&[])), 1 << 20).unwrap_err();
        assert_eq!(opensearch_id(&refused), Some(9), "NodeClosedException");
    }
}

#[test]
fn an_unreadable_request_is_an_illegal_argument() {
    let refused = ask_in(&handler(Some(recorded(16))), &[1, 2], 1 << 20).unwrap_err();
    assert!(
        refused
            .message
            .unwrap()
            .starts_with("an unreadable cluster state request")
    );
}

#[test]
fn an_answer_past_the_frame_is_an_internal_error() {
    let r = ClusterStateRequest {
        metadata: true,
        ..request(&[])
    };
    let refused = ask_in(&handler(Some(recorded(16))), &body(&r), 64).unwrap_err();
    assert_eq!(
        refused.message.as_deref(),
        Some("the cluster state answer is larger than a transport frame")
    );
}
