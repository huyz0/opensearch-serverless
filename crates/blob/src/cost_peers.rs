//! The calls a request made to other nodes, by node: how many and how long.
//! Kept in the request's own tally, bounded to [`NAMED`] names plus one for
//! the rest, so a request that calls many nodes holds a fixed amount.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use super::{RequestCost, capture};

/// The most distinct nodes named; calls to further nodes are added to
/// [`OTHERS`].
pub const NAMED: usize = 8;

/// The name the calls past [`NAMED`] nodes are added to.
pub const OTHERS: &str = "others";

/// One node's calls: its name, how many, and their summed wall nanoseconds.
pub type Leg = (String, u64, u64);

/// The legs of one request.
#[derive(Debug, Default)]
pub(crate) struct Legs(Mutex<Vec<Leg>>);

impl Legs {
    fn add(&self, node: &str, nanos: u64) {
        let mut legs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let at = legs.iter().position(|(n, _, _)| n == node).or_else(|| {
            if legs.len() >= NAMED {
                legs.iter().position(|(n, _, _)| n == OTHERS)
            } else {
                None
            }
        });
        if let Some(i) = at
            && let Some(leg) = legs.get_mut(i)
        {
            leg.1 = leg.1.saturating_add(1);
            leg.2 = leg.2.saturating_add(nanos);
            return;
        }
        let name = if legs.len() >= NAMED { OTHERS } else { node };
        legs.push((name.to_owned(), 1, nanos)); // ALLOC: one name, at most NAMED + 1 of them.
    }

    fn sorted(&self) -> Vec<Leg> {
        let mut out = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

impl RequestCost {
    /// The nodes this request called, slowest first.
    #[must_use]
    pub fn peer_legs(&self) -> Vec<Leg> {
        self.legs.sorted()
    }
}

/// Adds the time since its creation to a node's leg of the request on drop.
#[must_use = "the call is timed until the timer drops"]
pub struct PeerTimer<'a>(Option<(std::sync::Arc<RequestCost>, &'a str, Instant)>);

impl Drop for PeerTimer<'_> {
    fn drop(&mut self) {
        if let Some((cost, node, began)) = self.0.take() {
            let nanos = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
            cost.legs.add(node, nanos);
        }
    }
}

/// Times a call to `node` on this thread until the timer drops; nothing when
/// the thread works for no single request (a scope shared by several
/// requests adds to none). A failed call counts, and the time includes
/// decoding the answer.
pub fn peer_call(node: &str) -> PeerTimer<'_> {
    PeerTimer(capture().map(|cost| (cost, node, Instant::now())))
}

#[cfg(test)]
#[path = "cost_peers_tests.rs"]
mod tests;
