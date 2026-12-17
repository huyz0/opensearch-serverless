//! Ending the calls that wait on a process judged dead, and taking a socket
//! out of the pool once a call on it timed out.

use std::net::SocketAddr;
use std::ops::Deref;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use super::{Client, Connection};

impl Client {
    /// Closes every socket to the process `ephemeral_id` at `address`, so
    /// the calls waiting on it fail at once (an I/O error) instead of at
    /// their deadline: its owner was judged dead. A socket to another
    /// process at that address is left alone. What the failed calls did on
    /// the peer is unknown, as for any reset, so callers do not send them
    /// again.
    pub fn close_peer(&self, address: SocketAddr, ephemeral_id: &str) {
        let peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = peers.get(&address) {
            for connection in slot
                .connections
                .iter()
                .filter(|c| c.ephemeral_id == ephemeral_id)
            {
                connection.close();
            }
        }
    }

    /// Takes `connection` out of use after a call on it timed out once its
    /// request was sent: a peer whose host is gone leaves the socket open
    /// and silent, and each call reusing it would wait its whole deadline.
    /// The next call opens a fresh socket (room allowing), whose connect or
    /// handshake ends as unreached if the peer is really gone. The calls
    /// already on the socket keep waiting for their answers, and
    /// [`Client::close_peer`] still reaches them; it closes when the last
    /// of them ends, and counts against `connections_per_peer` until then.
    pub(super) fn retire(&self, connection: &Connection) {
        // Under the pool's lock, so no call is counted on it after this.
        let _peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        connection.retired.store(true, Ordering::Release);
    }
}

/// A call counted on its socket: when the last call on a retired socket
/// ends, the socket is closed, and its reader thread with it.
pub(super) struct Joined(Arc<Connection>);

impl Joined {
    /// Counts a call on `connection`; called under the pool's lock.
    pub(super) fn new(connection: Arc<Connection>) -> Self {
        connection.in_flight.fetch_add(1, Ordering::AcqRel);
        Self(connection)
    }
}

impl Deref for Joined {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.0
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        let before = self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
        if before == 1 && self.0.retired.load(Ordering::Acquire) {
            self.0.close();
        }
    }
}
