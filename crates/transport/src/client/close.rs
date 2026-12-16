//! Ending the calls that wait on a process judged dead.

use std::net::SocketAddr;
use std::sync::PoisonError;

use super::Client;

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
}
