//! `GET /_tasks?nodes=_all`: every node's running tasks in one answer, read
//! from the leases this node already holds, so a listing makes no request to
//! the store.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use oss_doc::mapping::json::write_str;
use oss_transport::actions::tasks::TaskRequest;

use super::tasks::Tasks;

/// The most peers asked at once.
const FANOUT: usize = 32;
/// How long one peer has to answer.
const PER_NODE: Duration = Duration::from_secs(3);
/// How long the whole listing may take; a peer not asked by then is reported
/// as failed.
const OVERALL: Duration = Duration::from_secs(10);

/// The opening of a node's listing and the two closing braces it ends with.
const OPEN: &str = r#"{"nodes":{"#;
const CLOSE: &str = "}}";

impl Tasks {
    /// The body of `GET /_tasks?nodes=_all`: this node's tasks and each peer's,
    /// those of `actions` when given, and `node_failures` naming each peer that
    /// did not answer in time or answered badly.
    pub(super) fn list_all(
        &self,
        actions: Option<&str>,
        detailed: bool,
        viewer: Option<&str>,
        now: u64,
    ) -> String {
        let local = self.listing_as(actions, detailed, viewer, now);
        let Some(forward) = self.forwarder() else {
            return local;
        };
        let mut peers = forward.peers();
        peers.retain(|id| id != self.node());
        peers.sort();
        peers.dedup();
        let started = Instant::now();
        let mut members: Vec<String> = Vec::new();
        let mut failed: Vec<(String, String)> = Vec::new();
        if let Some(inner) = inner_of(&local) {
            members.push(inner.to_owned());
        }
        for chunk in peers.chunks(FANOUT) {
            if started.elapsed() >= OVERALL {
                // ALLOC: one entry a peer, at most the peers held.
                failed.extend(chunk.iter().map(|id| (id.clone(), "timed out".to_owned())));
                continue;
            }
            let answers: Vec<_> = std::thread::scope(|scope| {
                let asked: Vec<_> = chunk
                    .iter()
                    .map(|id| {
                        let request = TaskRequest::list(actions).for_viewer(viewer);
                        scope.spawn(move || forward.call_within(id, request, PER_NODE))
                    })
                    .collect();
                asked.into_iter().map(|h| h.join()).collect()
            });
            for (id, answer) in chunk.iter().zip(answers) {
                match answer {
                    Ok(Ok(a)) if a.status == 200 => match inner_of(&a.body) {
                        Some(inner) => members.push(inner.to_owned()),
                        None => failed.push((id.clone(), "unreadable answer".to_owned())),
                    },
                    Ok(Ok(a)) => failed.push((id.clone(), format!("status {}", a.status))),
                    Ok(Err(e)) => failed.push((id.clone(), e.to_string())),
                    Err(_) => failed.push((id.clone(), "the call panicked".to_owned())),
                }
            }
        }
        let mut out = String::from(OPEN);
        out.push_str(&members.join(","));
        out.push('}');
        if !failed.is_empty() {
            out.push_str(r#","node_failures":["#);
            for (n, (id, reason)) in failed.iter().enumerate() {
                if n > 0 {
                    out.push(',');
                }
                out.push_str(r#"{"node_id":"#);
                write_str(&mut out, id);
                out.push_str(r#","reason":"#);
                write_str(&mut out, reason);
                out.push('}');
            }
            out.push(']');
        }
        let _ = write!(out, "}}");
        out
    }
}

/// The `"<node>":{...}` members of a listing body, without its wrapper.
fn inner_of(body: &str) -> Option<&str> {
    body.strip_prefix(OPEN)?.strip_suffix(CLOSE)
}

#[cfg(test)]
mod tests;
