use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::time::Duration;

use super::tune;
use crate::node::{DiscoveryNode, TransportAddress};
use crate::server::ServerConfig;
use crate::version::WireVersion;

fn config() -> ServerConfig {
    let node = DiscoveryNode {
        name: "n".into(),
        id: "n".into(),
        ephemeral_id: "e".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 9300,
        },
        stream_address: None,
        // ALLOC: none, an empty list.
        attributes: Vec::new(),
        // ALLOC: none, an empty list.
        roles: Vec::new(),
        version: WireVersion::SHELL,
    };
    let mut config = ServerConfig::new(node, "c", 1);
    config.write_timeout = Duration::from_secs(7);
    config.handshake_timeout = Duration::from_secs(3);
    config
}

#[test]
fn an_accepted_channel_sends_without_nagle_and_with_the_configured_timeouts() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let _client = TcpStream::connect(listener.local_addr().expect("address")).expect("connect");
    let (accepted, _) = listener.accept().expect("accept");
    assert!(
        !accepted.nodelay().expect("nodelay"),
        "an accepted socket starts with Nagle on"
    );
    tune(&accepted, &config());
    assert!(
        accepted.nodelay().expect("nodelay"),
        "an answer must not wait for a delayed ACK"
    );
    assert_eq!(
        accepted.write_timeout().expect("write"),
        Some(Duration::from_secs(7))
    );
    assert_eq!(
        accepted.read_timeout().expect("read"),
        Some(Duration::from_secs(3))
    );
}
