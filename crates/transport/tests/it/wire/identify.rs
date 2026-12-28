//! A client learns who answers at an address before it calls: a seed is
//! known by its address alone, and a call is signed to its recipient.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use oss_transport::client::{CallError, Client, ClientConfig};

use crate::wire::support::*;

#[test]
fn an_address_known_before_its_node_is_identified_by_its_handshake() {
    let budget = budget();
    let server = serve(config(), &budget, handlers(vec![]));
    let client = Client::new(ClientConfig::default(), budget.clone());
    let deadline = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        client.identify(server.address(), deadline).unwrap(),
        ("node-1".to_owned(), "eph-1".to_owned())
    );
    assert_eq!(
        client.sockets(),
        1,
        "the socket is kept for the call that follows"
    );
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    assert!(matches!(
        client.identify(closed, deadline),
        Err(CallError::Refused)
    ));
}
