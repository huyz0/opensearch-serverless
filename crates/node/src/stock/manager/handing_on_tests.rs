use oss_transport::exception::ids;

use super::*;

#[test]
fn every_action_gets_node_closed_while_handing_on() {
    for action in [
        "cluster:monitor/health",
        "indices:admin/create",
        "cluster:admin/plugin/something",
    ] {
        let e = answer(action, Unserved::HandingOn);
        assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(9)), "{action}");
        assert!(e.complete);
        assert_eq!(
            e.message.as_deref(),
            Some("node closed: this node is handing the cluster-manager role on")
        );
    }
}

#[test]
fn only_an_eligible_member_answers_unknown_actions_itself() {
    let dir = super::super::tests::Scratch::new("handing-on");
    let member = super::super::tests::member(&dir);
    let mut config = ServerConfig::new(member.local(member.bind), "c", 1);
    let mut handlers = Handlers::new();
    let committed = Arc::new(Committed::default());
    let mode = handing_on(false, (&mut config, &mut handlers), &committed);
    assert!(config.unknown.is_none(), "not found, as the server answers");
    assert!(handlers.is_empty(), "nor the term check");
    assert_eq!(mode.get(), Unserved::NotFound);
    let mode = handing_on(true, (&mut config, &mut handlers), &committed);
    assert!(config.unknown.is_some());
    assert!(handlers.contains_key(TERM));
    assert!(handlers.contains_key(HEALTH));
    assert!(handlers.contains_key(oss_stock_wire::index_settings::actions::GET));
    assert!(handlers.contains_key(oss_stock_wire::cluster_state::ACTION));
    assert_eq!(handlers.len(), 4);
    assert_eq!(mode.get(), Unserved::NotFound, "not until it leads");
    for each in [Unserved::HandingOn, Unserved::Leading, Unserved::NotFound] {
        mode.set(each);
        assert_eq!(mode.get(), each);
    }
}

#[test]
fn an_unknown_action_is_not_found_unless_this_node_leads_or_hands_on() {
    for action in ["internal:cluster/shard/started", "cluster:monitor/health"] {
        let e = answer(action, Unserved::NotFound);
        assert_eq!(
            e.kind,
            Some(ExceptionKind::OpenSearch(ids::ACTION_NOT_FOUND)),
            "{action}"
        );
    }
}

#[test]
fn a_leader_refuses_an_unserved_action_by_name() {
    let e = answer("indices:admin/create", Unserved::Leading);
    assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(68)));
    assert!(e.complete);
    assert_eq!(
        e.message.as_deref(),
        Some(
            "the Rust cluster manager does not serve [indices:admin/create] yet; give a Java node the cluster_manager role"
        )
    );
}

#[test]
fn a_leader_notes_each_unserved_action_once_in_a_bounded_table() {
    let handler = HandingOn {
        mode: Arc::new(Answering::default()),
        seen: Mutex::new(HashSet::new()),
    };
    assert!(handler.first_sight("indices:admin/mapping/auto_put"));
    assert!(!handler.first_sight("indices:admin/mapping/auto_put"));
    for i in 1..MAX_SEEN {
        assert!(handler.first_sight(&format!("a{i}")));
    }
    assert!(handler.first_sight("one more"), "a full table starts again");
    assert!(
        handler.first_sight("indices:admin/mapping/auto_put"),
        "and logs what it forgot once more"
    );
    assert!(handler.seen.lock().unwrap().len() <= MAX_SEEN);
}

#[test]
fn an_unknown_raw_mode_is_not_found() {
    assert_eq!(Unserved::of(7), Unserved::NotFound);
}

#[test]
fn the_handler_answers_by_the_mode_the_driver_set() {
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;
    let mode = Arc::new(Answering::default());
    let handler = HandingOn {
        mode: Arc::clone(&mode),
        seen: Mutex::new(HashSet::new()),
    };
    let variable = VariableHeader::default();
    let request = Request {
        action: "indices:admin/mapping/auto_put",
        variable: &variable,
        message: &[],
        version: WireVersion::SHELL,
    };
    let mut bytes = Vec::new();
    let mut out = Output::new(&mut bytes, 64);
    let kind = |r: Result<(), RemoteException>| r.unwrap_err().kind;
    let not_found = Some(ExceptionKind::OpenSearch(ids::ACTION_NOT_FOUND));
    assert_eq!(kind(handler.handle(&request, &mut out)), not_found);
    mode.set(Unserved::HandingOn);
    assert_eq!(
        kind(handler.handle(&request, &mut out)),
        Some(ExceptionKind::OpenSearch(9))
    );
    mode.set(Unserved::Leading);
    let refused = Some(ExceptionKind::OpenSearch(68));
    assert_eq!(kind(handler.handle(&request, &mut out)), refused);
    assert_eq!(kind(handler.handle(&request, &mut out)), refused);
    assert!(
        !handler.first_sight("indices:admin/mapping/auto_put"),
        "noted once while leading"
    );
}
