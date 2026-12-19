//! Where to find a voter when no live lease names it: the address the
//! voter list gives (`1=n1@host:port`), resolved when asked and confirmed by
//! the transport handshake, which names the node and process answering
//! there. With the leases themselves on the group, a quorum lost for
//! longer than a lease lifetime, or a cold start of every node, leaves no
//! live lease to find a voter by; without this the voters could never
//! reach each other again.

use std::collections::HashMap;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_transport::client::Client;

use super::link::PeerProcess;

/// How long a confirmed process is used without asking again.
pub const CONFIRMED_FOR: Duration = Duration::from_secs(10);

/// The longest one handshake may take, whatever the call allows.
const CONFIRM_DEADLINE: Duration = Duration::from_secs(2);

/// How long a node whose address did not confirm is not asked again: a
/// dead listed voter costs one probe a window, not one a call.
pub const REFUSED_FOR: Duration = Duration::from_secs(1);

/// The node id and process id answering at an address by its deadline.
pub type Identify = dyn Fn(SocketAddr, Instant) -> Option<(String, String)> + Send + Sync;

/// The socket address a `host:port` names now.
pub type Resolve = dyn Fn(&str) -> Option<SocketAddr> + Send + Sync;

/// The voters' listed addresses, and the processes confirmed at them.
pub struct AddressBook {
    listed: HashMap<String, String>,
    confirmed: Mutex<HashMap<String, (PeerProcess, Instant)>>,
    /// When each node's address last failed to confirm.
    failed: Mutex<HashMap<String, Instant>>,
    identify: Box<Identify>,
    resolve: Box<Resolve>,
}

impl AddressBook {
    /// The book of `listed` (`(node id, host:port)`), resolved by `resolve`
    /// and confirmed by `identify`.
    #[must_use]
    pub fn new(
        listed: &[(String, String)],
        identify: Box<Identify>,
        resolve: Box<Resolve>,
    ) -> Self {
        Self {
            // ALLOC: one entry a listed voter, at most seven.
            listed: listed.iter().cloned().collect(),
            confirmed: Mutex::new(HashMap::new()),
            failed: Mutex::new(HashMap::new()),
            identify,
            resolve,
        }
    }

    /// The book of `listed`, resolved by the system resolver and confirmed
    /// by `client`'s handshake.
    #[must_use]
    pub fn over(listed: &[(String, String)], client: Arc<Client>) -> Self {
        Self::new(
            listed,
            Box::new(move |address, deadline| client.identify(address, deadline).ok()),
            Box::new(|text| text.to_socket_addrs().ok()?.next()),
        )
    }

    /// Whether no voter is listed with an address.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.listed.is_empty()
    }

    /// Whether `node` is listed with an address.
    #[must_use]
    pub fn lists(&self, node: &str) -> bool {
        self.listed.contains_key(node)
    }

    /// The process confirmed at `node`'s address within
    /// [`CONFIRMED_FOR`]. No request.
    #[must_use]
    pub fn remembered(&self, node: &str) -> Option<PeerProcess> {
        let confirmed = self
            .confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (process, at) = confirmed.get(node)?;
        (at.elapsed() < CONFIRMED_FOR).then(|| process.clone())
    }

    /// The process at `node`'s listed address, asked now within `timeout`
    /// (at most two seconds): `None` when the node is not listed, failed to
    /// confirm within [`REFUSED_FOR`], its address does not resolve,
    /// nothing answers, or another node answers there.
    pub fn confirm(&self, node: &str, timeout: Duration) -> Option<PeerProcess> {
        let text = self.listed.get(node)?;
        {
            let failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
            if failed
                .get(node)
                .is_some_and(|at| at.elapsed() < REFUSED_FOR)
            {
                return None;
            }
        }
        let found = self.ask(node, text, timeout);
        if found.is_none() {
            self.failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                // ALLOC: one entry a listed voter, at most seven.
                .insert(node.to_owned(), Instant::now());
        }
        found
    }

    fn ask(&self, node: &str, text: &str, timeout: Duration) -> Option<PeerProcess> {
        let address = (self.resolve)(text)?;
        let deadline = Instant::now().checked_add(timeout.min(CONFIRM_DEADLINE))?;
        let (node_id, ephemeral_id) = (self.identify)(address, deadline)?;
        if node_id != node {
            return None;
        }
        let process = PeerProcess {
            node_id,
            ephemeral_id,
            address,
            zone: None,
        };
        self.confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one entry a listed voter, at most seven.
            .insert(node.to_owned(), (process.clone(), Instant::now()));
        Some(process)
    }

    /// Drops what was confirmed for `node`: a call there failed, so the
    /// next one asks again.
    pub fn forget(&self, node: &str) {
        self.confirmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(node);
    }
}

#[cfg(test)]
#[path = "address_book_tests.rs"]
mod tests;
