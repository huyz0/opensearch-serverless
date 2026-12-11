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

/// Holds every read sent without the copy lane's header until let go;
/// answers each as not held.
#[derive(Default)]
struct Searches {
    held: std::sync::Mutex<bool>,
    open: std::sync::Condvar,
    entered: std::sync::atomic::AtomicUsize,
}

/// The handler over shared [`Searches`].
struct Serve(Arc<Searches>);

impl oss_transport::server::Handler for Serve {
    fn handle(
        &self,
        request: &oss_transport::server::Request<'_>,
        out: &mut oss_transport::stream::Output<'_>,
    ) -> Result<(), RemoteException> {
        let (key, value) = oss_transport::actions::blob::COPY_READ_LANE_HEADER;
        let copy = request
            .variable
            .request_headers
            .iter()
            .any(|(k, v)| k == key && v == value);
        if !copy {
            let s = &self.0;
            let mut held = s.held.lock().unwrap();
            *held = true;
            // Counted under the lock: a let-go seen after this is not lost.
            s.entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while *held {
                held = s.open.wait(held).unwrap();
            }
        }
        BlobReadResponse::NotFound
            .write(out)
            .map_err(|_| RemoteException::status("write", "INTERNAL_SERVER_ERROR"))
    }
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_copy_read_is_served_on_its_own_lane_while_searches_fill_theirs() {
    use oss_transport::actions::blob::{BLOB_READ_ACTION, COPY_READ_LANE_HEADER};
    use oss_transport::auth::{Guarded, identity};
    use oss_transport::server::{Handlers, Lane, Server, ServerConfig};
    let at = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0));
    let mut config =
        ServerConfig::new(crate::boot::transport::describe("holder", "e1", at), "c", 2);
    let lane = |header: Option<(&str, &str)>| Lane {
        actions: vec![BLOB_READ_ACTION.to_owned()],
        workers: 1,
        queue: 1,
        header: header.map(|(k, v)| (k.to_owned(), v.to_owned())),
    };
    config.lanes = vec![lane(None), lane(Some(COPY_READ_LANE_HEADER))];
    let searches = Arc::new(Searches::default());
    let auth = Arc::new(Authenticator::new(
        AuthConfig {
            identity: identity("holder", "e1"),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(|| 1_000_000),
    ));
    let mut handlers = Handlers::new();
    // Checked as every internal action is: the lane header must be signed.
    let guarded = Guarded::new(auth, Serve(Arc::clone(&searches)));
    handlers.insert(BLOB_READ_ACTION.to_owned(), Arc::new(guarded));
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::Transport, 64 << 20)
            .expect("fits"),
    );
    let server = Server::bind(at, config, budget, handlers).expect("bind");
    let address = server.address().to_string();
    let search = {
        let address = address.clone();
        std::thread::spawn(move || read_from(&peer(&address, Duration::from_secs(10))))
    };
    // Lets the search go however the test ends, so a failure never hangs.
    struct LetGo(Arc<Searches>);
    impl Drop for LetGo {
        fn drop(&mut self) {
            *self
                .0
                .held
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
            self.0.open.notify_all();
        }
    }
    let let_go = LetGo(Arc::clone(&searches));
    let until = Instant::now() + Duration::from_secs(5);
    while searches.entered.load(std::sync::atomic::Ordering::SeqCst) == 0 && Instant::now() < until
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        searches.entered.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a search holds its lane's worker"
    );
    let copy = peer(&address, Duration::from_secs(2)).on_lane(COPY_READ_LANE_HEADER);
    let started = Instant::now();
    assert_eq!(
        copy.read_within(&ask(), Duration::from_secs(2), &mut |answer| {
            assert_eq!(answer, BlobReadResponse::NotFound);
            Ok(())
        }),
        Ok(())
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "not queued behind the search"
    );
    drop(let_go);
    assert_eq!(search.join().unwrap(), Ok(()));
}

// docs/specs/ebs-accept AC-6
#[test]
fn a_read_within_waits_no_longer_than_it_is_given() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap().to_string();
    let peer = peer(&address, Duration::from_secs(10));
    let started = Instant::now();
    assert_eq!(
        peer.read_within(&ask(), Duration::from_millis(300), &mut |_| Ok(())),
        Err(BlobError::Unavailable)
    );
    let took = started.elapsed();
    assert!(took < Duration::from_secs(2), "took {took:?}");
    drop(silent);
}
