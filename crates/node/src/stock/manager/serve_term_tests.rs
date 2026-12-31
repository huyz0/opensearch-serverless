use oss_stock_cluster_state::ClusterState;
use oss_transport::frame::VariableHeader;
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::*;

fn state() -> ClusterState {
    let mut state = super::super::super::rest::health::compute::tests::recorded(20);
    state.cluster_name = "rig".to_owned();
    state.version = 42;
    state.metadata.cluster_uuid = "uuid-1".to_owned();
    state.metadata.coordination.term = 7;
    state
}

fn ask(check: &TermCheck) -> Result<Vec<u8>, RemoteException> {
    let variable = VariableHeader::default();
    let request = Request {
        action: TERM,
        variable: &variable,
        message: &[],
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    let mut out = Output::new(&mut bytes, 1 << 16);
    check.handle(&request, &mut out)?;
    Ok(bytes)
}

#[test]
fn a_leader_answers_the_term_and_version_of_the_state_it_applied() {
    let check = TermCheck {
        mode: Arc::new(Answering::default()),
        committed: Arc::new(Committed::default()),
    };
    check.mode.set(Unserved::Leading);
    check.committed.applied(Arc::new(state()));
    let bytes = ask(&check).unwrap();
    let mut input = Input::new(&bytes);
    assert_eq!(input.string("name").unwrap(), "rig");
    assert_eq!(input.string("uuid").unwrap(), "uuid-1");
    assert_eq!(input.long("term").unwrap(), 7);
    assert_eq!(input.long("version").unwrap(), 42);
    assert_eq!(
        input.byte("remote").unwrap(),
        0,
        "writeOptionalBoolean(false)"
    );
    assert_eq!(input.remaining(), 0);
}

#[test]
fn a_member_that_does_not_lead_tells_the_sender_to_retry() {
    let check = TermCheck {
        mode: Arc::new(Answering::default()),
        committed: Arc::new(Committed::default()),
    };
    check.committed.applied(Arc::new(state()));
    for mode in [Unserved::NotFound, Unserved::HandingOn] {
        check.mode.set(mode);
        let e = ask(&check).unwrap_err();
        assert_eq!(
            e.kind,
            Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
            "{mode:?}"
        );
        assert!(e.complete);
    }
    let leading_with_nothing = TermCheck {
        mode: Arc::new(Answering::default()),
        committed: Arc::new(Committed::default()),
    };
    leading_with_nothing.mode.set(Unserved::Leading);
    let e = ask(&leading_with_nothing).unwrap_err();
    assert_eq!(
        e.kind,
        Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
        "no state applied yet"
    );
    assert!(e.complete);
}

#[test]
fn a_term_answer_past_the_frame_is_refused() {
    let check = TermCheck {
        mode: Arc::new(Answering::default()),
        committed: Arc::new(Committed::default()),
    };
    check.mode.set(Unserved::Leading);
    check.committed.applied(Arc::new(state()));
    let variable = VariableHeader::default();
    let request = Request {
        action: TERM,
        variable: &variable,
        message: &[],
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    let mut out = Output::new(&mut bytes, 4);
    assert!(check.handle(&request, &mut out).is_err());
}
