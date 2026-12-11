//! Asking the other nodes for their top queries
//! (`docs/specs/query-insights-cluster`): what a node answers from, who it
//! can ask, and the fan-out with its timeouts. The transport side is
//! `insights_forward`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_transport::actions::insights::{InsightsRequest, InsightsResponse};
use serde_json::Value;

use super::insights_merge::{Rank, merge};

/// The most peers asked at once.
const FANOUT: usize = 32;

/// A node's own top queries, as the REST body its `local=true` answer is.
pub trait LocalInsights: Send + Sync {
    /// The status and body for `request`, from this node's windows alone.
    fn answer(&self, request: &InsightsRequest) -> (u16, String);
}

/// The other nodes a node can ask.
pub trait InsightPeers: Send + Sync {
    /// The ids of the nodes this node holds an unrevoked lease for, itself
    /// included.
    fn peers(&self) -> Vec<String>;

    /// Asks `node` for its top queries, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// The node could not be reached or its answer could not be read.
    fn ask(
        &self,
        node: &str,
        request: &InsightsRequest,
        timeout: Duration,
    ) -> Result<InsightsResponse, String>;
}

/// What the peers answered.
#[derive(Debug, Default)]
pub struct Gathered {
    /// The best records of the peers that answered, worst first, at most the
    /// size asked.
    pub merged: Vec<Value>,
    /// How many peers answered.
    pub answered: usize,
    /// The peers asked, those that did not answer included.
    pub asked: usize,
    /// Each peer that did not answer, with why.
    pub failures: Vec<(String, String)>,
}

/// Asks every peer but `me`, 32 at a time (a slow peer holds one place, not a
/// group), each for at most `per_node` and the time left of `overall`; a peer
/// not started by the deadline is a failure. Each answer is folded into the
/// best `request.size` records and dropped, so what is held is bounded by the
/// size, not by the peers. The order starts at a different peer each time, so
/// the peers at the end are not always the ones a deadline cuts.
pub fn gather(
    peers: &dyn InsightPeers,
    me: &str,
    request: &InsightsRequest,
    rank: Rank,
    per_node: Duration,
    overall: Duration,
) -> Gathered {
    let mut ids = peers.peers();
    ids.retain(|id| id != me);
    ids.sort();
    ids.dedup();
    if !ids.is_empty() {
        let turn = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| usize::try_from(d.subsec_nanos()).unwrap_or(0));
        let by = turn.checked_rem(ids.len()).unwrap_or(0);
        ids.rotate_left(by);
    }
    let size = usize::try_from(request.size).unwrap_or(1_000);
    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let state = Mutex::new(Gathered {
        asked: ids.len(),
        ..Gathered::default()
    });
    let fail = |id: &str, why: String| {
        let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
        st.failures.push((id.to_owned(), why)); // ALLOC: one entry a failed peer.
    };
    std::thread::scope(|scope| {
        for _ in 0..FANOUT.min(ids.len()) {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(id) = ids.get(at) else { return };
                    let left = overall.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        fail(id, "timed out".to_owned());
                        continue;
                    }
                    match peers.ask(id, request, per_node.min(left)) {
                        Ok(a) if a.status == 200 => match records_of(&a.body) {
                            Some(records) => {
                                let mut st = state.lock().unwrap_or_else(PoisonError::into_inner);
                                let held = std::mem::take(&mut st.merged);
                                st.merged = merge(vec![held, records], rank, size);
                                st.answered = st.answered.saturating_add(1);
                            }
                            None => fail(id, "unreadable answer".to_owned()),
                        },
                        Ok(a) => fail(id, format!("status {}", a.status)),
                        Err(e) => fail(id, e),
                    }
                }
            });
        }
    });
    state.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// The `top_queries` or `live_queries` of an answer's body.
fn records_of(body: &str) -> Option<Vec<Value>> {
    let mut whole = serde_json::from_str::<Value>(body).ok()?;
    let list = if whole.get("top_queries").is_some() {
        whole.get_mut("top_queries")?
    } else {
        whole.get_mut("live_queries")?
    };
    match list.take() {
        Value::Array(records) => Some(records),
        _ => None,
    }
}

#[cfg(test)]
#[path = "insights_peers_tests.rs"]
mod tests;
