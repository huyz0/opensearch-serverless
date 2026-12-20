//! A group that does not answer is not asked again for a moment
//! (`#[cfg(test)]`, docs/specs/ebs-state-role AC-35).

use super::*;
use crate::state_role::link::LinkError;
use crate::state_role::link::PeerProcess;
use oss_state::command::{Query, Reply};
use oss_state::store::Exchange;
use oss_state::wire::Request;
use oss_transport::actions::state::StateFrame;

struct Down;

impl Peer for Down {
    fn call(
        &self,
        _node: &str,
        _action: &'static str,
        _frame: &StateFrame,
        _timeout: Duration,
    ) -> Result<Vec<u8>, LinkError> {
        Err(LinkError::Unreachable)
    }
}

#[test]
fn after_a_call_runs_out_its_deadline_the_next_fails_at_once() {
    let group = Group::new(
        GROUP,
        vec![(0, "n0".to_owned())],
        Arc::new(Down),
        ClientSettings {
            deadline: Duration::from_millis(300),
            attempt: Duration::from_millis(100),
            backoff: Duration::from_millis(5),
            cooldown: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    );
    let ask = Request::Query(Query::Range);
    let started = Instant::now();
    assert_eq!(group.exchange(&ask), None);
    assert!(started.elapsed() >= Duration::from_millis(100));
    let second = Instant::now();
    assert_eq!(group.exchange(&ask), None::<Reply>);
    assert!(
        second.elapsed() < Duration::from_millis(50),
        "{:?}",
        second.elapsed()
    );
}

#[test]
fn a_call_to_a_process_that_replaced_the_leased_one_is_known_not_to_have_been_sent() {
    use crate::state_role::link::{PeerProcess, TransportLink};
    let cluster = Cluster::new("wrongpeer", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let address = cluster.addresses.lock().unwrap()[0].expect("address");
    // The lease names another process id than the one listening.
    let link = TransportLink::new(
        Arc::new(oss_transport::client::Client::new(
            oss_transport::client::ClientConfig::default(),
            budget(),
        )),
        auth(&identity("n1", "e1")),
        Box::new(move |node: &str| {
            Some(PeerProcess {
                node_id: node.to_owned(),
                ephemeral_id: "a-process-that-is-gone".to_owned(),
                address,
                zone: None,
            })
        }),
    );
    let frame = StateFrame {
        group: GROUP,
        body: vec![0],
        ..StateFrame::default()
    };
    let got = link.call(
        &node_name(0),
        oss_transport::actions::state::CALL_ACTION,
        &frame,
        Duration::from_secs(5),
    );
    assert_eq!(got, Err(LinkError::Unreachable));
}

#[test]
fn a_call_whose_connect_timed_out_is_known_not_to_have_been_sent() {
    use crate::state_role::link::{PeerProcess, TransportLink};
    // An address no host answers: the connect runs out its deadline.
    let address: std::net::SocketAddr = "10.255.255.1:9".parse().unwrap();
    let link = TransportLink::new(
        Arc::new(oss_transport::client::Client::new(
            oss_transport::client::ClientConfig::default(),
            budget(),
        )),
        auth(&identity("n1", "e1")),
        Box::new(move |node: &str| {
            Some(PeerProcess {
                node_id: node.to_owned(),
                ephemeral_id: "e".to_owned(),
                address,
                zone: None,
            })
        }),
    );
    let frame = StateFrame {
        group: GROUP,
        body: vec![0],
        ..StateFrame::default()
    };
    let got = link.call(
        &node_name(0),
        oss_transport::actions::state::CALL_ACTION,
        &frame,
        Duration::from_millis(300),
    );
    assert_eq!(got, Err(LinkError::Unreachable));
}

#[test]
fn a_write_goes_on_to_the_next_member_when_the_first_one_is_not_the_leased_process() {
    use crate::state_role::link::{PeerProcess, TransportLink};
    let mut cluster = Cluster::new("wrongpeerwrite", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    // Member 0, the first the client asks, goes; the others elect.
    cluster.stop(0);
    cluster.wait("another leader", |c| c.leader().is_some_and(|l| l != 0));
    let addresses = Arc::clone(&cluster.addresses);
    let link = Arc::new(TransportLink::new(
        Arc::new(oss_transport::client::Client::new(
            oss_transport::client::ClientConfig::default(),
            budget(),
        )),
        auth(&identity("client", "ec")),
        Box::new(move |node: &str| {
            let i: usize = node.strip_prefix('n')?.parse().ok()?;
            let address = (*addresses.lock().ok()?.get(i)?)?;
            Some(PeerProcess {
                node_id: node.to_owned(),
                // Member 0 is leased as a process that is gone.
                ephemeral_id: if i == 0 {
                    "gone".to_owned()
                } else {
                    format!("e{i}")
                },
                address,
                zone: None,
            })
        }),
    ));
    let store = GroupClient::open(
        GROUP,
        cluster.names.clone(),
        link,
        ClientSettings {
            deadline: Duration::from_secs(20),
            attempt: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    );
    // A definite refusal from the first member lets the write go on to
    // the next: it is applied once, never reported ambiguous.
    assert!(matches!(
        store.create("k", b"v"),
        Ok(oss_blob::register::SwapOutcome::Applied(_))
    ));
    let mut buf = [0u8; 8];
    assert!(store.read("k", &mut buf).unwrap().is_some());
}

#[test]
fn a_service_that_stopped_answers_calls_and_messages_at_once() {
    let cluster = Cluster::new("stopped", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let service = cluster.members[1].slot.get().expect("service");
    service.stop();
    let started = Instant::now();
    let reply = service.call(Request::Query(Query::Range), Duration::from_secs(10));
    assert!(matches!(reply, Reply::NotLeader(None)), "{reply:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    let reply = service.call(Request::Op(oss_state::Op::Noop), Duration::from_secs(10));
    assert!(matches!(reply, Reply::NotLeader(None)), "{reply:?}");
    assert!(!service.recv(
        0,
        oss_state::Msg::PreVoteReply {
            term: 1,
            granted: false
        }
    ));
}

/// A client over a link no lease names any voter to, the voters listed with
/// their addresses when `listed`.
fn unleased(cluster: &Cluster, listed: bool) -> Arc<dyn StateStore> {
    leased(cluster, listed, false)
}

/// A client of `cluster`'s group whose link finds the voters at their
/// listed addresses when `listed`, and, when `stale`, finds a live lease
/// for each naming a process that has gone (another ephemeral id at the
/// same address).
fn leased(cluster: &Cluster, listed: bool, stale: bool) -> Arc<dyn StateStore> {
    let client = Arc::new(Client::new(ClientConfig::default(), budget()));
    let addresses: Vec<(String, String)> = cluster
        .addresses
        .lock()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, a)| (node_name(i), a.expect("address").to_string()))
        .collect();
    let mut link = TransportLink::new(
        Arc::clone(&client),
        auth(&identity("client", "ec")),
        Box::new({
            let addresses = addresses.clone();
            move |node: &str| {
                let (_, address) = addresses.iter().find(|(n, _)| n == node && stale)?;
                Some(PeerProcess {
                    node_id: node.to_owned(),
                    ephemeral_id: "gone".to_owned(),
                    address: address.parse().ok()?,
                    zone: None,
                })
            }
        }),
    );
    if listed {
        link = link.with_addresses(Arc::new(AddressBook::over(&addresses, client)));
    }
    Arc::new(GroupClient::open(
        GROUP,
        cluster.names.clone(),
        Arc::new(link),
        ClientSettings {
            deadline: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    ))
}

#[test]
fn voters_no_live_lease_names_are_reached_at_their_listed_addresses() {
    let cluster = Cluster::new("listed", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    assert!(
        unleased(&cluster, false).create("x", b"v").is_err(),
        "with no lease and no address a voter cannot be found"
    );
    let store = unleased(&cluster, true);
    store
        .create("x", b"v")
        .expect("reached through the listed addresses");
    let mut buf = [0u8; 8];
    let read = store.read("x", &mut buf).unwrap().expect("written");
    assert_eq!(&buf[..read.len], b"v");
}

#[test]
fn a_lease_naming_a_process_gone_gives_way_to_the_listed_address() {
    let cluster = Cluster::new("stale", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    assert!(
        leased(&cluster, false, true).create("x", b"v").is_err(),
        "the gone processes do not answer"
    );
    leased(&cluster, true, true)
        .create("x", b"v")
        .expect("reached at the listed addresses");
}

#[test]
fn a_voter_s_messages_count_only_from_the_process_at_its_listed_address() {
    let cluster = Cluster::new("gated", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let at: Vec<(String, String)> = cluster
        .addresses
        .lock()
        .unwrap()
        .iter()
        .take(3)
        .enumerate()
        .map(|(i, a)| (node_name(i), a.expect("address").to_string()))
        .collect();
    let client = Arc::new(Client::new(ClientConfig::default(), budget()));
    // Every member takes the others' messages only from the processes
    // their addresses answer as (e0, e1, e2).
    let book = Arc::new(AddressBook::over(&at, client));
    for member in &cluster.members {
        member
            .groups
            .set_gate(crate::state_role::ProcessGate::new(Arc::clone(&book)));
    }
    // A message is one empty heartbeat answer's worth: the gate decides
    // before it is read, and a refusal is an error to the sender.
    let frame = StateFrame {
        group: GROUP,
        body: vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        ..Default::default()
    };
    let call = |who: &str| {
        link(&cluster.addresses, who).call("n0", REPLICA_ACTION, &frame, Duration::from_secs(2))
    };
    let send = |who: &str| call(who).is_ok();
    let until = Instant::now() + Duration::from_secs(5);
    while !send(&identity("n1", "e1")) {
        assert!(Instant::now() < until, "n1's own process never taken");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A second process signing as n1, answering at no listed address.
    // Its refusal is a busy answer to the sender, as a dropped message:
    // no handshake again, no peer taken as gone.
    for _ in 0..5 {
        assert_eq!(call(&identity("n1", "copy")), Err(LinkError::Busy));
    }
    assert!(send(&identity("n1", "e1")));
    // The group still runs with the gate in place: n1 and n2 are taken
    // from their own processes.
    let store = cluster.client();
    store
        .create("gated", b"v")
        .expect("a write through the group");
}
