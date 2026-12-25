use super::resolve;

#[test]
fn seeds_resolve_with_their_port_and_unresolved_ones_are_left_out() {
    let seeds = [
        "127.0.0.1:9301".to_owned(),
        "[::1]:9302".to_owned(),
        "localhost:9303".to_owned(),
        "no-such-host.invalid:9300".to_owned(),
    ];
    let resolved = resolve(&seeds, true);
    let ports: Vec<i32> = resolved.iter().map(|a| a.port).collect();
    assert_eq!(ports, [9301, 9302, 9303]);
    assert_eq!(resolved[1].host, "::1");
    assert!(resolved[1].ip.is_ipv6());
}

// docs/specs/stock-transport-tls AC-6
#[test]
fn a_refusal_is_remembered_once_and_other_failures_are_not_refusals() {
    use oss_transport::client::CallError;
    use oss_transport::exception::RemoteException;
    let refusals = super::Refusals::default();
    let refused = CallError::Remote(RemoteException::status(
        "not in nodes_dn",
        "INTERNAL_SERVER_ERROR",
    ));
    refusals.note("127.0.0.1:9300", &refused);
    refusals.note("127.0.0.1:9300", &refused);
    refusals.note("127.0.0.1:9300", &CallError::Unreached);
    let seen = refusals.0.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen.contains(&("127.0.0.1:9300".to_owned(), "not in nodes_dn".to_owned())));
}
