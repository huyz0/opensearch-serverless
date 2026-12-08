//! A peer read over the transport (docs/specs/ebs-peer-reads AC-3, AC-5):
//! a peer that never answers costs at most the deadline; a busy one is
//! told apart from one that is gone.

use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_format::NodeLease;
use oss_transport::auth::{AuthConfig, Authenticator, SecretSource, Secrets};
use oss_transport::client::{Client, ClientConfig};
use oss_transport::exception::RemoteException;

use super::*;

struct Fixed(Arc<[NodeLease]>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0)
    }
}

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: "ab".repeat(32),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

fn peer(address: &str, timeout: Duration) -> TimedPeer<Fixed> {
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::Transport, 64 << 20)
            .expect("fits"),
    );
    let client = Arc::new(Client::new(ClientConfig::default(), budget));
    let auth = Arc::new(Authenticator::new(
        AuthConfig {
            identity: "reader".to_owned(),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(|| 1_000_000),
    ));
    let lease = NodeLease::new("holder", "e1", address, i64::MAX);
    let leases = Fixed(vec![lease].into());
    TimedPeer::new(TransportPeer::new(client, auth, leases, "holder"), timeout)
}

fn ask() -> BlobReadRequest {
    BlobReadRequest {
        key: "seg/a".to_owned(),
        start: 0,
        len: 16,
        ..BlobReadRequest::default()
    }
}

fn read_from(peer: &TimedPeer<Fixed>) -> BlobResult<()> {
    peer.read(&ask(), &mut |_| Ok(()))
}

// docs/specs/ebs-peer-reads AC-5
#[test]
fn a_peer_that_never_answers_costs_at_most_the_deadline() {
    // Accepts, then says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap().to_string();
    let deadline = Duration::from_millis(300);
    let peer = peer(&address, deadline);
    let started = Instant::now();
    assert_eq!(read_from(&peer), Err(BlobError::Unavailable));
    let took = started.elapsed();
    assert!(
        took >= Duration::from_millis(250),
        "the call never waited: {took:?}"
    );
    assert!(took < Duration::from_secs(2), "took {took:?}");
    drop(silent);
}

#[test]
fn a_peer_with_nothing_listening_or_no_lease_is_unavailable() {
    let gone = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = gone.local_addr().unwrap().to_string();
    drop(gone);
    assert_eq!(
        read_from(&peer(&address, Duration::from_millis(300))),
        Err(BlobError::Unavailable)
    );
    assert_eq!(
        read_from(&peer("not an address", Duration::from_millis(300))),
        Err(BlobError::Unavailable)
    );
}

#[test]
fn a_full_lane_or_no_free_socket_is_busy_and_other_failures_are_not() {
    assert!(busy(&CallError::Busy));
    assert!(busy(&CallError::Remote(RemoteException::status(
        "lane full",
        "TOO_MANY_REQUESTS"
    ))));
    assert!(!busy(&CallError::Remote(RemoteException::status(
        "no such action",
        "BAD_REQUEST"
    ))));
    assert!(!busy(&CallError::Timeout));
    assert!(!busy(&CallError::Refused));
}
