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
fn a_leader_answers_the_term_and_version_of_the_newest_state_it_committed() {
    let check = TermCheck {
        mode: Arc::new(Answering::default()),
    };
    check.mode.set(Unserved::Leading);
    check.mode.newest.offer_state(&state());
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
    };
    check.mode.newest.offer_state(&state());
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
    };
    check.mode.set(Unserved::Leading);
    check.mode.newest.offer_state(&state());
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

#[test]
fn only_a_newer_term_or_version_replaces_the_one_held() {
    let newest = Newest::default();
    assert_eq!(newest.get(), None);
    let at = |term, version| {
        Arc::new(TermVersion {
            cluster_name: "rig".to_owned(),
            cluster_uuid: "uuid-1".to_owned(),
            term,
            version,
        })
    };
    let held = |n: &Newest| n.get().map(|t| (t.term, t.version));
    newest.offer(&at(7, 42));
    newest.offer(&at(7, 41));
    assert_eq!(held(&newest), Some((7, 42)), "an older version is late");
    newest.offer(&at(7, 43));
    assert_eq!(held(&newest), Some((7, 43)));
    newest.offer_state(&state());
    assert_eq!(
        held(&newest),
        Some((7, 43)),
        "an applied state behind the commit"
    );
    newest.offer(&at(6, 99));
    assert_eq!(held(&newest), Some((7, 43)), "an older term is late");
    newest.offer(&at(8, 1));
    assert_eq!(
        held(&newest),
        Some((8, 1)),
        "a new term wins at any version"
    );
}

#[test]
fn the_driver_notes_each_commit_and_apply_for_the_term_check() {
    let answering = Answering::default();
    note(&answering, &Out::Apply(Arc::new(state())));
    assert_eq!(
        answering.newest.get().map(|t| t.version),
        Some(42),
        "applied"
    );
    let mut later = TermVersion::of(&state());
    later.version = 43;
    note(&answering, &Out::Committed(Arc::new(later)));
    assert_eq!(
        answering.newest.get().map(|t| t.version),
        Some(43),
        "committed"
    );
    let fail = Out::Fail {
        request: oss_stock_coordination::RequestId(1),
        exception: Box::default(),
    };
    note(&answering, &fail);
    assert_eq!(
        answering.newest.get().map(|t| t.version),
        Some(43),
        "nothing else"
    );
}

#[test]
fn a_member_that_stepped_down_refuses_though_it_holds_a_commit() {
    let check = TermCheck {
        mode: Arc::new(Answering::default()),
    };
    check.mode.newest.offer_state(&state());
    check.mode.set(Unserved::Leading);
    assert!(ask(&check).is_ok());
    for mode in [Unserved::HandingOn, Unserved::NotFound] {
        check.mode.set(mode);
        let e = ask(&check).unwrap_err();
        assert_eq!(
            e.kind,
            Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
            "{mode:?}"
        );
    }
}
