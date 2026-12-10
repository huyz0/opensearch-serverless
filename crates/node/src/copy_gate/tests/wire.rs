//! docs/specs/ebs-recopy-time AC-2, AC-3 and AC-5 over a real transport:
//! a holder's handler drops an ask that waited past its deadline, a bulk
//! ask waits on the bulk lane while writers' asks fill theirs, and an older
//! holder's refusal to read a request reaches the gate as malformed.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use oss_blob::{MemState, StateStore};
use oss_cluster::holdings::Holdings;
use oss_cluster::pins::{CommitKey, Files};
use oss_transport::actions::copy_confirm::{
    BULK_LANE_HEADER, COPY_CONFIRM_ACTION, MALFORMED_CONFIRM,
};
use oss_transport::auth::{AuthConfig, Authenticator, Guarded, SecretSource, Secrets, identity};
use oss_transport::client::{Client, ClientConfig};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Handlers, Lane, Request, Server, ServerConfig};
use oss_transport::stream::Output;

use super::*;
use crate::copy_confirm::{
    ConfirmHandler, CopyFailure, CopyFiles, GroupRecord, Holder, HolderState,
};
use crate::copy_gate::link::TransportConfirmLink;

struct Secret;

impl SecretSource for Secret {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::new(Secrets {
            generation: 1,
            current: "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff".to_owned(),
            previous: None,
            rotated_at_millis: 0,
        }))
    }

    fn refresh(&self) {}
}

fn budget() -> oss_mem::MemoryBudget {
    oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(64 << 20)
            .with_pool(oss_mem::Pool::Transport, 64 << 20)
            .expect("pool"),
    )
}

fn auth(identity: &str) -> Arc<Authenticator> {
    Arc::new(Authenticator::new(
        AuthConfig {
            identity: identity.to_owned(),
            window_millis: 60_000,
            replay_capacity: 64,
        },
        Arc::new(Secret),
        Arc::new(|| 1_000_000),
    ))
}

fn link() -> TransportConfirmLink {
    TransportConfirmLink::new(
        Arc::new(Client::new(ClientConfig::default(), budget())),
        auth("w"),
    )
}

/// A copier whose first copy waits until let go; it counts every copy.
#[derive(Default)]
struct Blocking {
    open: Mutex<bool>,
    wake: Condvar,
    copies: AtomicUsize,
}

impl Blocking {
    fn open(&self) {
        *self.open.lock().expect("open") = true;
        self.wake.notify_all();
    }
}

impl CopyFiles for Blocking {
    fn copy(
        &self,
        _: (&str, Option<&str>),
        _: CommitKey,
        _: Files,
        _: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        if self.copies.fetch_add(1, Ordering::SeqCst) == 0 {
            let mut open = self.open.lock().expect("open");
            while !*open {
                open = self.wake.wait(open).expect("open");
            }
        }
        Ok(())
    }

    fn release(&self, _: &str, _: u64) -> Result<(), CopyFailure> {
        Ok(())
    }
}

struct Valid;

impl HolderState for Valid {
    fn draining(&self) -> bool {
        false
    }

    fn self_valid(&self) -> bool {
        true
    }
}

/// A shared handler as a handler.
struct Shared(Arc<dyn Handler>);

impl Handler for Shared {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        self.0.handle(request, out)
    }
}

/// A holder server with a writers' lane and a bulk lane of one worker each.
fn holder(handler: Arc<dyn Handler>) -> (Server, NodeLease) {
    let at = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let mut config = ServerConfig::new(crate::boot::transport::describe("h", "e-h", at), "c", 2);
    let lane = |header| Lane {
        actions: vec![COPY_CONFIRM_ACTION.to_owned()],
        workers: 1,
        queue: 4,
        header,
    };
    let (key, value) = BULK_LANE_HEADER;
    config.lanes = vec![lane(None), lane(Some((key.to_owned(), value.to_owned())))];
    let mut handlers = Handlers::new();
    // Checked as every internal action is: the bulk header must be signed.
    let guarded = Guarded::new(auth(&identity("h", "e-h")), Shared(handler));
    handlers.insert(COPY_CONFIRM_ACTION.to_owned(), Arc::new(guarded));
    let server = Server::bind(at, config, budget(), handlers).expect("bind");
    let mut lease = NodeLease::new("h", "e-h", &server.address().to_string(), NOW + 60_000);
    lease.set_zone(Some("b".to_owned()));
    (server, lease)
}

fn confirming(copier: &Arc<Blocking>) -> Arc<dyn Handler> {
    let state = Arc::new(MemState::new(16 << 20)) as Arc<dyn StateStore>;
    let holdings = Holdings::claim(state, "b/", "h", "e-h").expect("claim");
    let holder = Holder::new(
        Arc::clone(copier) as Arc<dyn CopyFiles>,
        Arc::new(GroupRecord::new(Arc::new(holdings))),
        Arc::new(Valid),
        Arc::default(),
    );
    Arc::new(ConfirmHandler::new(Some(Arc::new(holder))))
}

fn ask(shard: u32) -> CopyConfirmRequest {
    CopyConfirmRequest {
        index_uuid: "u".to_owned(),
        shard,
        term: 1,
        generation: 1,
        files: vec![file("_0.cfs")],
        ..CopyConfirmRequest::default()
    }
}

fn after(millis: u64) -> Instant {
    Instant::now() + Duration::from_millis(millis)
}

#[test]
fn a_queued_ask_past_its_deadline_is_refused_by_the_handler_with_no_copy() {
    let copier = Arc::new(Blocking::default());
    let (server, lease) = holder(confirming(&copier));
    let link = Arc::new(link());
    let first = {
        let (link, lease) = (Arc::clone(&link), lease.clone());
        std::thread::spawn(move || link.confirm(&lease, &ask(0), after(10_000)))
    };
    let waited = || copier.copies.load(Ordering::SeqCst) == 1;
    let until = after(5_000);
    while !waited() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(waited(), "the first ask holds the lane's worker");
    let late = {
        let (link, lease) = (Arc::clone(&link), lease.clone());
        let request = CopyConfirmRequest {
            deadline_millis: Some(50),
            ..ask(1)
        };
        std::thread::spawn(move || link.confirm(&lease, &request, after(10_000)))
    };
    let until = after(5_000);
    while server.in_flight() < 2 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.in_flight(), 2, "one running, the late one queued");
    std::thread::sleep(Duration::from_millis(150));
    copier.open();
    assert_eq!(
        late.join().expect("late"),
        Ok(CopyConfirmResponse::Refused(Refusal::Expired))
    );
    assert!(matches!(
        first.join().expect("first"),
        Ok(CopyConfirmResponse::Confirmed { .. })
    ));
    assert_eq!(
        copier.copies.load(Ordering::SeqCst),
        1,
        "no copy for the late ask"
    );
}

#[test]
fn a_bulk_ask_is_answered_while_writers_asks_hold_their_lane() {
    let copier = Arc::new(Blocking::default());
    let (_server, lease) = holder(confirming(&copier));
    let link = Arc::new(link());
    let first = {
        let (link, lease) = (Arc::clone(&link), lease.clone());
        std::thread::spawn(move || link.confirm(&lease, &ask(0), after(10_000)))
    };
    let until = after(5_000);
    while copier.copies.load(Ordering::SeqCst) == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        copier.copies.load(Ordering::SeqCst),
        1,
        "the writers' lane is held"
    );
    let bulk = CopyConfirmRequest {
        bulk: true,
        ..ask(1)
    };
    let answer = link.confirm(&lease, &bulk, after(3_000));
    assert!(
        matches!(answer, Ok(CopyConfirmResponse::Confirmed { .. })),
        "{answer:?}"
    );
    copier.open();
    assert!(first.join().expect("first").is_ok());
}

/// Answers as a holder that cannot read the request, or another failure.
struct Refusing(&'static str);

impl Handler for Refusing {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(RemoteException::status(self.0, "BAD_REQUEST"))
    }
}

#[test]
fn an_older_holders_refusal_to_read_reaches_the_gate_as_malformed() {
    let (_server, lease) = holder(Arc::new(Refusing(MALFORMED_CONFIRM)));
    assert_eq!(
        link().confirm(&lease, &ask(0), after(3_000)),
        Err(LinkError::Malformed)
    );
    let (_other, lease) = holder(Arc::new(Refusing("something else")));
    assert_eq!(
        link().confirm(&lease, &ask(0), after(3_000)),
        Err(LinkError::Lost)
    );
}
