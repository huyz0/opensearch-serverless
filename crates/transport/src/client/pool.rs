//! Which socket a call goes out on: an idle one reused, one opened while
//! the peer has room, or the least busy shared at the cap.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::close::Joined;
use super::socket::{GIVE_UP_EVERY, before_send};
use super::{CallError, Client, Connection, PeerId};

impl Client {
    /// Who answers at `address`: the node id and ephemeral id its transport
    /// handshake gave, from a socket already open there or one opened now.
    /// For an address known before its node is, such as a seed host: a call
    /// is signed to its recipient, so the caller learns it first.
    ///
    /// # Errors
    ///
    /// [`CallError`] when no socket can be had by `deadline`.
    pub fn identify(
        &self,
        address: std::net::SocketAddr,
        deadline: Instant,
    ) -> Result<(String, String), CallError> {
        let peer = PeerId {
            address,
            ephemeral_id: None,
            zone: None,
        };
        let joined = self.connection(&peer, (deadline, &|| false), None)?;
        // ALLOC: two short ids, once a seed is asked.
        Ok((joined.node_id.clone(), joined.ephemeral_id.clone()))
    }

    /// The node that answers at `address`, as its transport handshake
    /// described it, from a socket already open there or one opened now:
    /// for a caller that learns a peer by its address, such as a stock
    /// node's discovery.
    ///
    /// # Errors
    ///
    /// [`CallError`] when no socket can be had by `deadline`;
    /// [`CallError::WrongPeer`] when the handshake described no node.
    pub fn describe(
        &self,
        address: std::net::SocketAddr,
        deadline: Instant,
    ) -> Result<crate::node::DiscoveryNode, CallError> {
        let peer = PeerId {
            address,
            ephemeral_id: None,
            zone: None,
        };
        let joined = self.connection(&peer, (deadline, &|| false), None)?;
        joined
            .node
            .clone()
            .ok_or(CallError::WrongPeer("a handshake that describes no node"))
    }

    /// A socket to `peer` with room for another request, opened if none
    /// has, with this call counted on it under the pool's lock, so a retire
    /// never closes a socket a call was just handed.
    ///
    /// An idle socket is reused; otherwise a socket is opened while the
    /// peer has fewer than `connections_per_peer` open or opening; at the
    /// cap the least busy is shared. A retired socket counts against the
    /// cap until it closes but takes no new call. A socket to another
    /// process at the address (another ephemeral id) is closed, never
    /// reused.
    /// With `quick`, a socket opened for this call has the connect timeout
    /// (or the shorter bound in it) for its connect and handshakes
    /// together, not the call's deadline.
    pub(super) fn connection(
        &self,
        peer: &PeerId,
        (deadline, give_up): (Instant, &dyn Fn() -> bool),
        quick: Option<Duration>,
    ) -> Result<Joined, CallError> {
        // A wait for room asks `give_up` once a slice, not once a spin:
        // nothing has been sent while it waits.
        let mut asked = Slices(Instant::now());
        // The peer's failed opens counted when this call first waited for
        // another's open: once one failed since (the host refused, dropped
        // the connect, or accepted and never answered) and no other open is
        // still running, this call fails too, as unreached, rather than open
        // and wait the same again.
        let mut waited_at: Option<u64> = None;
        loop {
            let open_one = {
                let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
                let slot = peers.entry(peer.address).or_default();
                slot.connections.retain(|c| {
                    let stale = peer
                        .ephemeral_id
                        .as_ref()
                        .is_some_and(|expected| *expected != c.ephemeral_id);
                    if stale {
                        c.close();
                    }
                    !stale && !c.dead.load(Ordering::Acquire)
                });
                let room = slot.connections.len().saturating_add(slot.opening)
                    < self.config.connections_per_peer;
                let least_busy = slot
                    .connections
                    .iter()
                    .filter(|c| !c.retired.load(Ordering::Acquire))
                    .min_by_key(|c| c.in_flight.load(Ordering::Acquire))
                    .filter(|c| !room || c.in_flight.load(Ordering::Acquire) == 0);
                if let Some(c) = least_busy {
                    return Ok(Joined::new(Arc::clone(c)));
                }
                // An open failed since this call began to wait: it opens
                // none of its own, and fails once the others are done.
                let failed_since = waited_at.is_some_and(|n| n != slot.failed_opens);
                if failed_since && slot.opening == 0 {
                    return Err(CallError::Unreached);
                }
                let open_one = room && !failed_since;
                if open_one {
                    slot.opening = slot.opening.saturating_add(1);
                } else if waited_at.is_none() {
                    waited_at = Some(slot.failed_opens);
                }
                open_one
            };
            if !open_one {
                // Every slot is opening: wait for one to finish.
                if Instant::now() >= deadline {
                    return Err(CallError::Busy);
                }
                if asked.due() && give_up() {
                    return Err(CallError::Unreached);
                }
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            let opened = self.open_counted(peer, (deadline, give_up), quick);
            let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
            let slot = peers.entry(peer.address).or_default();
            slot.opening = slot.opening.saturating_sub(1);
            match opened {
                Ok(Some(connection)) => {
                    slot.connections.push(Arc::clone(&connection));
                    return Ok(Joined::new(connection));
                }
                Ok(None) => {
                    drop(peers);
                    // The client's socket cap is reached.
                    if Instant::now() >= deadline {
                        return Err(CallError::Busy);
                    }
                    if asked.due() && give_up() {
                        return Err(CallError::Unreached);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    // Counted only when the peer failed it: not this call's
                    // own deadline or giving up, nor a stale process id.
                    if matches!(e, CallError::Refused | CallError::Unreached)
                        && Instant::now() < deadline
                        && !give_up()
                    {
                        slot.failed_opens = slot.failed_opens.wrapping_add(1);
                    }
                    return Err(e);
                }
            }
        }
    }

    /// Opens a socket within the client's socket cap: `None` at the cap.
    fn open_counted(
        &self,
        peer: &PeerId,
        until: (Instant, &dyn Fn() -> bool),
        quick: Option<Duration>,
    ) -> Result<Option<Arc<Connection>>, CallError> {
        if self.sockets.fetch_add(1, Ordering::AcqRel) >= self.config.max_outbound_sockets {
            self.sockets.fetch_sub(1, Ordering::AcqRel);
            return Ok(None);
        }
        self.traffic.outbound.fetch_add(1, Ordering::Relaxed);
        self.open(peer, until, quick)
            .map_err(before_send)
            .map(Some)
            .inspect_err(|_| {
                self.sockets.fetch_sub(1, Ordering::AcqRel);
                self.traffic.outbound.fetch_sub(1, Ordering::Relaxed);
            })
    }
}

/// When a wait last asked whether to give up.
struct Slices(Instant);

impl Slices {
    /// Whether a [`GIVE_UP_EVERY`] passed since the last time this said so.
    fn due(&mut self) -> bool {
        let now = Instant::now();
        if now.saturating_duration_since(self.0) < GIVE_UP_EVERY {
            return false;
        }
        self.0 = now;
        true
    }
}
