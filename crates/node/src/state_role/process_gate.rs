//! Which process of a listed voter the replica handler takes messages
//! from, with the leases on the group: the one confirmed at the voter's
//! listed address. A second process started under the same node id on
//! another host (a copied disk, a wrong address list) signs as that node
//! but answers at no listed address, so the group never counts its votes
//! or its acknowledgements. A message from a process not confirmed yet is
//! refused, as the network may drop it, while one handshake with the
//! node's listed address runs off the transport worker; the process that
//! answers there is then the one taken, until another does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::address_book::AddressBook;

/// The longest one confirmation may take.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(2);

/// The least time between two handshakes with one node's address: a
/// process that keeps sending and is never confirmed costs one a second.
const ASK_EVERY: Duration = Duration::from_secs(1);

/// The process taken for each listed voter, and the confirmations under
/// way.
pub struct ProcessGate {
    book: Arc<AddressBook>,
    /// Node id to the process id confirmed at its listed address.
    taken: Mutex<HashMap<String, String>>,
    /// When each node's address was last asked, and whether that
    /// handshake is still under way.
    asked: Mutex<HashMap<String, (Instant, bool)>>,
}

impl ProcessGate {
    /// The gate a node's replica handler runs with: one over `book` when
    /// the leases are on the group and any voter is listed, else none.
    #[must_use]
    pub fn when(book: Option<&Arc<AddressBook>>, leases_on_group: bool) -> Option<Arc<Self>> {
        book.filter(|_| leases_on_group)
            .map(|book| Self::new(Arc::clone(book)))
    }

    /// A gate over the voters `book` lists.
    #[must_use]
    pub fn new(book: Arc<AddressBook>) -> Arc<Self> {
        Arc::new(Self {
            book,
            // ALLOC: one entry a listed voter, at most seven.
            taken: Mutex::new(HashMap::new()),
            // ALLOC: as above.
            asked: Mutex::new(HashMap::new()),
        })
    }

    /// Whether a message from `node`'s process `process` is taken: always
    /// for a node the book does not list; for a listed one, only from the
    /// process confirmed at its address, as the book last confirmed it
    /// within its ten seconds, else as this gate last took it. A taken
    /// process whose confirmation has aged out is still admitted while its
    /// address is asked again in the background, so a process the address
    /// no longer answers as stops counting within a handshake; an
    /// unconfirmed one is refused, its refusal logged, and the address
    /// asked. One handshake a node at a time, at most one a second; never
    /// blocks on the network.
    pub fn admits(self: &Arc<Self>, node: &str, process: &str) -> bool {
        if !self.book.lists(node) {
            return true;
        }
        // What the address answered as lately, for this gate or for the
        // link's own calls, is the process taken.
        match self.book.remembered(node) {
            Some(found) => self.take(node, &found.ephemeral_id),
            None => self.ask(node, None),
        }
        let admitted = self
            .taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(node)
            .is_some_and(|p| p == process);
        if !admitted {
            self.ask(node, Some(process));
        }
        admitted
    }

    fn take(&self, node: &str, process: &str) {
        self.taken
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            // ALLOC: one entry a listed voter, at most seven.
            .insert(node.to_owned(), process.to_owned());
    }

    // Asks `node`'s address who answers there, on a thread of its own;
    // logs a refused `process` once an ask.
    fn ask(self: &Arc<Self>, node: &str, refused: Option<&str>) {
        {
            let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            if asked
                .get(node)
                .is_some_and(|(at, running)| *running || at.elapsed() < ASK_EVERY)
            {
                return;
            }
            // ALLOC: one entry a listed voter, at most seven.
            asked.insert(node.to_owned(), (Instant::now(), true));
        }
        if let Some(process) = refused {
            oss_obs::warn!(
                "state replica message refused: the sender is not the process confirmed at its listed address",
                node = node,
                process = process
            );
        }
        let done = Finished(Arc::clone(self), node.to_owned());
        // A thread that does not start drops `done` here: a message a
        // second from now asks again.
        let _ = std::thread::Builder::new()
            .name("state-process-gate".into())
            .spawn(move || {
                // What answers is remembered by the book, where the next
                // message finds it and takes it.
                let _ = done.0.book.confirm(&done.1, CONFIRM_TIMEOUT);
                drop(done);
            });
    }
}

/// Marks a node's ask finished when dropped, however the ask ended.
struct Finished(Arc<ProcessGate>, String);

impl Drop for Finished {
    fn drop(&mut self) {
        if let Some(entry) = self
            .0
            .asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&self.1)
        {
            entry.1 = false;
        }
    }
}

#[cfg(test)]
#[path = "process_gate_tests.rs"]
mod tests;
