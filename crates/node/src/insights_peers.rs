//! Asking the other nodes for their top queries
//! (`docs/specs/query-insights-cluster`): what a node answers from, who it
//! can ask, and the fan-out with its timeouts. The transport side is
//! `insights_forward`.

use std::time::{Duration, Instant};

use oss_transport::actions::insights::{InsightsRequest, InsightsResponse};
use serde_json::Value;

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
    /// The records of each peer that answered.
    pub answers: Vec<Vec<Value>>,
    /// The peers asked, those that did not answer included.
    pub asked: usize,
    /// Each peer that did not answer, with why.
    pub failures: Vec<(String, String)>,
}

/// Asks every peer but `me`, at most 32 at once, each for
/// `per_node` and all for `overall`; a peer not asked by then is a failure.
pub fn gather(
    peers: &dyn InsightPeers,
    me: &str,
    request: &InsightsRequest,
    per_node: Duration,
    overall: Duration,
) -> Gathered {
    let mut ids = peers.peers();
    ids.retain(|id| id != me);
    ids.sort();
    ids.dedup();
    let mut out = Gathered {
        asked: ids.len(),
        ..Gathered::default()
    };
    let started = Instant::now();
    for chunk in ids.chunks(FANOUT) {
        if started.elapsed() >= overall {
            // ALLOC: one entry a peer, at most the peers held.
            out.failures
                .extend(chunk.iter().map(|id| (id.clone(), "timed out".to_owned())));
            continue;
        }
        let answers: Vec<_> = std::thread::scope(|scope| {
            let asked: Vec<_> = chunk
                .iter()
                .map(|id| scope.spawn(move || peers.ask(id, request, per_node)))
                .collect();
            asked.into_iter().map(|h| h.join()).collect()
        });
        for (id, answer) in chunk.iter().zip(answers) {
            match answer {
                Ok(Ok(a)) if a.status == 200 => match records_of(&a.body) {
                    Some(records) => out.answers.push(records),
                    None => out
                        .failures
                        .push((id.clone(), "unreadable answer".to_owned())),
                },
                Ok(Ok(a)) => out
                    .failures
                    .push((id.clone(), format!("status {}", a.status))),
                Ok(Err(e)) => out.failures.push((id.clone(), e)),
                Err(_) => out
                    .failures
                    .push((id.clone(), "the call panicked".to_owned())),
            }
        }
    }
    out
}

/// The `top_queries` of an answer's body.
fn records_of(body: &str) -> Option<Vec<Value>> {
    match serde_json::from_str::<Value>(body)
        .ok()?
        .get_mut("top_queries")?
        .take()
    {
        Value::Array(records) => Some(records),
        _ => None,
    }
}

#[cfg(test)]
#[path = "insights_peers_tests.rs"]
mod tests;
