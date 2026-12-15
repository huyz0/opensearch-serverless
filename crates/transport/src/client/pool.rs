//! Choosing the socket a call goes on: an idle one reused, a new one
//! opened while the peer has room and the client's socket cap allows, or
//! the least busy one shared.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use super::socket::before_send;
use super::{CallError, Client, Connection, PeerId};

impl Client {
    /// A socket to `peer` with room for another request, opened if none has.
    ///
    /// An idle socket is reused; otherwise a socket is opened while the
    /// peer has fewer than `connections_per_peer` open or opening; at the
    /// cap the least busy is shared. A socket to another process at the
    /// address (another ephemeral id) is closed, never reused.
    pub(super) fn connection(
        &self,
        peer: &PeerId,
        deadline: Instant,
    ) -> Result<Arc<Connection>, CallError> {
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
                    .min_by_key(|c| c.in_flight.load(Ordering::Acquire))
                    .filter(|c| !room || c.in_flight.load(Ordering::Acquire) == 0);
                if let Some(c) = least_busy {
                    return Ok(Arc::clone(c));
                }
                if room {
                    slot.opening = slot.opening.saturating_add(1);
                }
                room
            };
            if !open_one {
                // Every slot is opening: wait for one to finish.
                if Instant::now() >= deadline {
                    return Err(CallError::Busy);
                }
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            let opened = self.open_counted(peer, deadline);
            let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
            let slot = peers.entry(peer.address).or_default();
            slot.opening = slot.opening.saturating_sub(1);
            match opened {
                Ok(Some(connection)) => {
                    slot.connections.push(Arc::clone(&connection));
                    return Ok(connection);
                }
                Ok(None) => {
                    drop(peers);
                    // The client's socket cap is reached.
                    if Instant::now() >= deadline {
                        return Err(CallError::Busy);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Opens a socket within the client's socket cap: `None` at the cap.
    fn open_counted(
        &self,
        peer: &PeerId,
        deadline: Instant,
    ) -> Result<Option<Arc<Connection>>, CallError> {
        if self.sockets.fetch_add(1, Ordering::AcqRel) >= self.config.max_outbound_sockets {
            self.sockets.fetch_sub(1, Ordering::AcqRel);
            return Ok(None);
        }
        self.open(peer, deadline)
            .map_err(before_send)
            .map(Some)
            .inspect_err(|_| {
                self.sockets.fetch_sub(1, Ordering::AcqRel);
            })
    }
}
