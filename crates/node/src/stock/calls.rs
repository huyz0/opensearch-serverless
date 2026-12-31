//! The driver's blocking work, each on a short-lived thread of its own:
//! a call to a peer, a connect with its handshake, a resolve of the seed
//! hosts. At most [`MAX_IN_FLIGHT`] run at once; each ends as an
//! [`Event`] back on the driver's queue.

use std::collections::HashSet;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use oss_stock_coordination::actions::JOIN;
use oss_stock_coordination::{CallFailure, CallId};
use oss_transport::client::{Call, CallError, Client, PeerId};
use oss_transport::node::{DiscoveryNode, TransportAddress};

use super::driver::Event;
use super::errors;

/// The most jobs running at once; past it a job fails at once, which the
/// follower counts as a failed call and retries on its own clock.
pub(crate) const MAX_IN_FLIGHT: usize = 64;
/// How long a call or connect may take: the longest of the follower's own
/// timeouts (`cluster.publish.timeout`), which also fails the call first.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a join may wait. The Java's join has no timeout: the manager
/// answers after validating the node and publishing a state with it.
const JOIN_TIMEOUT: Duration = Duration::from_secs(3600);

/// Starts jobs, bounded by [`MAX_IN_FLIGHT`].
pub(crate) struct Jobs {
    client: Arc<Client>,
    events: SyncSender<Event>,
    in_flight: Arc<AtomicUsize>,
    refusals: Arc<Refusals>,
}

/// The refusals a peer answered a connect with, each logged once: a node
/// whose certificate the cluster does not list would otherwise retry in
/// silence, or log the same refusal every second.
#[derive(Default)]
pub(crate) struct Refusals(Mutex<HashSet<(String, String)>>);

/// The most distinct refusals remembered; past it each is logged again.
const MAX_REFUSALS: usize = 64;

impl Refusals {
    /// Logs `error` from `address` unless it was logged before; only a
    /// failure the peer answered is a refusal.
    pub(crate) fn note(&self, address: &str, error: &CallError) {
        let (CallError::Remote(remote) | CallError::Unauthorized(remote)) = error else {
            return;
        };
        let message = remote.root().message.as_deref().unwrap_or_default();
        let mut seen = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.len() >= MAX_REFUSALS {
            seen.clear();
        }
        // ALLOC: one address and message per distinct refusal, at most MAX_REFUSALS.
        if seen.insert((address.to_owned(), message.to_owned())) {
            oss_obs::warn!(
                "stock peer refused the connection",
                peer = address,
                reason = message
            );
        }
    }
}

impl Jobs {
    pub(crate) fn new(client: Arc<Client>, events: SyncSender<Event>) -> Self {
        Self {
            client,
            events,
            in_flight: Arc::new(AtomicUsize::new(0)),
            refusals: Arc::default(),
        }
    }

    /// Runs `job` on a thread of its own and returns `None`, or returns
    /// `refused` when [`MAX_IN_FLIGHT`] are running or no thread starts,
    /// for the driver to feed itself.
    fn spawn(&self, job: impl FnOnce() -> Event + Send + 'static, refused: Event) -> Option<Event> {
        if self.in_flight.fetch_add(1, Ordering::AcqRel) >= MAX_IN_FLIGHT {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            oss_obs::warn!(
                "stock coordination jobs at their bound",
                bound = MAX_IN_FLIGHT
            );
            return Some(refused);
        }
        let events = self.events.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let started = thread::Builder::new()
            // ALLOC: one thread name a job, a static string.
            .name("stock-coordination-call".into())
            .spawn(move || {
                let event = job();
                let _ = events.send(event);
                // Counted until its answer is queued, so a stalled driver
                // stops new jobs rather than piling up finished ones.
                in_flight.fetch_sub(1, Ordering::AcqRel);
            });
        if let Err(e) = started {
            self.in_flight.fetch_sub(1, Ordering::AcqRel);
            oss_obs::warn!(
                "stock coordination job not started",
                why = e.to_string().as_str()
            );
            return Some(refused);
        }
        None
    }

    /// Connects to `address` and reads the node its handshake describes.
    pub(crate) fn connect(&self, address: TransportAddress) -> Option<Event> {
        let client = Arc::clone(&self.client);
        let refusals = Arc::clone(&self.refusals);
        let refused = Event::ConnectFailed {
            address: address.clone(),
        };
        self.spawn(
            move || match socket(&address).and_then(|at| {
                client.describe(at, deadline(CALL_TIMEOUT)).map_err(|e| {
                    refusals.note(&at.to_string(), &e);
                })
            }) {
                Ok(node) => Event::Connected {
                    address,
                    node: Box::new(node),
                },
                Err(()) => Event::ConnectFailed { address },
            },
            refused,
        )
    }

    /// Sends `body` as `action` to `to`, failing it past `timeout` (by
    /// default the follower's: [`JOIN_TIMEOUT`] for a join, else
    /// [`CALL_TIMEOUT`]); a publication's body is shared by every
    /// addressee.
    pub(crate) fn send(
        &self,
        (call, timeout): (CallId, Option<Duration>),
        to: DiscoveryNode,
        action: &'static str,
        body: impl AsRef<[u8]> + Send + 'static,
    ) -> Option<Event> {
        let refused = Event::Answered {
            call,
            result: Err(CallFailure::TimedOut),
            lost: None,
            remote: None,
            unsent: true,
        };
        let Ok(address) = socket(&to.address) else {
            return Some(Event::Answered {
                call,
                result: Err(CallFailure::Disconnected),
                lost: None,
                remote: None,
                unsent: false,
            });
        };
        let timeout = timeout.unwrap_or(if action == JOIN {
            JOIN_TIMEOUT
        } else {
            CALL_TIMEOUT
        });
        let client = Arc::clone(&self.client);
        self.spawn(
            move || {
                let peer = PeerId {
                    address,
                    ephemeral_id: Some(to.ephemeral_id.clone()),
                    zone: None,
                };
                let call_spec = Call {
                    action,
                    headers: &[],
                    compress: false,
                    deadline: deadline(timeout),
                };
                match client.call(&peer, call_spec, |out| out.bytes(body.as_ref())) {
                    Ok(answer) => Event::Answered {
                        call,
                        result: Ok(answer.message().to_vec()),
                        lost: None,
                        remote: None,
                        unsent: false,
                    },
                    Err(error) => {
                        if let CallError::OtherVersion(version) = &error {
                            oss_obs::warn!(
                                "stock peer speaks another version",
                                peer = to.name.as_str(),
                                version = version.to_string().as_str()
                            );
                        }
                        let remote = match &error {
                            CallError::Remote(remote) | CallError::Unauthorized(remote) => {
                                // ALLOC: the node's failure, once per failed call.
                                Some(Box::new(remote.clone()))
                            }
                            _ => None,
                        };
                        let (failure, gone) = errors::failure(error);
                        Event::Answered {
                            call,
                            result: Err(failure),
                            lost: gone.then(|| Box::new(to)),
                            remote,
                            unsent: false,
                        }
                    }
                }
            },
            refused,
        )
    }

    /// Resolves `seeds` again, as the Java's peer finder does each round.
    pub(crate) fn resolve(&self, seeds: Arc<[String]>) -> Option<Event> {
        self.spawn(
            move || Event::Seeds(resolve(&seeds, false)),
            Event::Seeds(Vec::new()),
        )
    }
}

/// When a call started now with `timeout` must end.
fn deadline(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout).unwrap_or(now)
}

/// The socket address of a transport address.
fn socket(address: &TransportAddress) -> Result<SocketAddr, ()> {
    let port = u16::try_from(address.port).map_err(|_| ())?;
    Ok(SocketAddr::new(address.ip, port))
}

/// Resolves `discovery.seed_hosts` entries, already `host:port` or
/// `[ipv6]:port`, to transport addresses; a seed that does not resolve is
/// logged (a warning when `loud`) and left out.
pub(crate) fn resolve(seeds: &[String], loud: bool) -> Vec<TransportAddress> {
    seeds
        .iter()
        .filter_map(|seed| {
            let host = seed.rsplit_once(':').map_or("", |(h, _)| h);
            let host = host.trim_start_matches('[').trim_end_matches(']');
            match seed.to_socket_addrs().map(|mut at| at.next()) {
                Ok(Some(at)) => Some(TransportAddress {
                    ip: at.ip(),
                    // ALLOC: one host name a seed, at most MAX_SEEDS.
                    host: host.to_owned(),
                    port: i32::from(at.port()),
                }),
                Ok(None) | Err(_) => {
                    if loud {
                        oss_obs::warn!("seed host does not resolve", seed = seed.as_str());
                    } else {
                        oss_obs::debug!("seed host does not resolve", seed = seed.as_str());
                    }
                    None
                }
            }
        })
        .collect() // ALLOC: one address a seed, at most MAX_SEEDS.
}

#[cfg(test)]
#[path = "calls_tests.rs"]
mod tests;
