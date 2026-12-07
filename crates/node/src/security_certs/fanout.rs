//! `GET api/certificates[/{nodeId}]` across the nodes: this node answers from its view, each
//! other selected node over the transport, 32 at a time, as `GET /_tasks?nodes=_all` asks them.
//! Nodes come from the leases this node already holds, so a call makes no request to the store.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_cluster::LeaseClock;
use oss_doc::mapping::json::write_str;
use oss_format::NodeLease;
use oss_mem::{Exhausted, Pool};
use oss_transport::actions::security_certs::{CERTS_ACTION, CertType, MAX_CERTS_BODY};
use oss_transport::auth::Authenticator;
use oss_transport::client::Client;

use super::{Certificates, read_peer};
use crate::forward::ForwardError;
use crate::forward_call::{owner_of, signed_call};
use crate::push_link::Leases;

/// The most peers asked at once.
pub(super) const FANOUT: usize = 32;
/// How long one peer has to answer.
pub(super) const PER_NODE: Duration = Duration::from_secs(3);

/// The calls a certificates listing makes to other nodes.
pub trait CertSend: Send + Sync {
    /// The leases this node holds, itself included.
    fn members(&self) -> Arc<[NodeLease]>;

    /// The lease clock's time, against which a lease has expired.
    fn now_millis(&self) -> i64;

    /// Asks node `node_id` for its `certificates` object, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// [`ForwardError`]: nothing sent, the call failed, or the answer did not decode.
    fn call(
        &self,
        node_id: &str,
        cert_type: CertType,
        timeout: Duration,
    ) -> Result<String, ForwardError>;
}

/// Sends certificate calls over the transport client, signed.
pub struct CertForwarder<L> {
    client: Arc<Client>,
    auth: Arc<Authenticator>,
    leases: L,
    clock: Arc<dyn LeaseClock>,
}

impl<L: Leases> CertForwarder<L> {
    /// A forwarder calling through `client`, signing with `auth`, finding nodes in `leases`
    /// and telling a live one by `clock`.
    pub fn new(
        client: Arc<Client>,
        auth: Arc<Authenticator>,
        leases: L,
        clock: Arc<dyn LeaseClock>,
    ) -> Self {
        Self {
            client,
            auth,
            leases,
            clock,
        }
    }
}

impl<L: Leases> CertSend for CertForwarder<L> {
    fn members(&self) -> Arc<[NodeLease]> {
        self.leases.current()
    }

    fn now_millis(&self) -> i64 {
        self.clock.now_millis()
    }

    fn call(
        &self,
        node_id: &str,
        cert_type: CertType,
        timeout: Duration,
    ) -> Result<String, ForwardError> {
        let (lease, address) = owner_of(&self.leases, node_id)?;
        let answer = signed_call(
            &self.client,
            &self.auth,
            CERTS_ACTION,
            (&lease, address),
            timeout,
            1,
            |out| cert_type.write(out),
        )?;
        read_peer(answer.message()).ok_or(ForwardError::BadAnswer)
    }
}

/// Another node's answer over the transport, or why there is none.
fn ask(
    forward: Option<&Arc<dyn CertSend>>,
    id: &str,
    cert_type: CertType,
    left: Duration,
) -> Result<String, String> {
    if left.is_zero() {
        // ALLOC: a fixed reason, on a failure only.
        return Err("timed out".to_owned());
    }
    let forward = forward.ok_or_else(|| ForwardError::NoPeer.to_string())?;
    forward
        .call(id, cert_type, left.min(PER_NODE))
        .map_err(|e| e.to_string())
}

/// One selected node: its id and the name the answer shows.
struct Chosen {
    id: String,
    name: String,
}

/// Whether `nodes` (stock's `{nodeId}`: comma-separated ids or names, `_local`, `_all`) picks
/// the node `id` named `name`, `local` being this node's id.
fn picks(nodes: &[&str], id: &str, name: &str, local: &str) -> bool {
    nodes.is_empty()
        || nodes.iter().any(|n| match *n {
            "_all" | "*" => true,
            "_local" => id == local,
            n => n == id || n == name,
        })
}

impl Certificates {
    /// The body of `GET api/certificates[/{nodeId}]` for `cert_type`, asking each other selected
    /// live node within `overall`; a node that does not answer in time or answers badly is
    /// counted in `failed` and listed in `failures`.
    ///
    /// # Errors
    ///
    /// [`Exhausted`] when the request-body pool cannot hold every answer and the body built
    /// from them.
    pub fn gather(
        &self,
        nodes: Option<&str>,
        cert_type: CertType,
        overall: Duration,
    ) -> Result<String, Exhausted> {
        let nodes: Vec<&str> = nodes
            .into_iter()
            .flat_map(|n| n.split(','))
            .map(str::trim)
            .filter(|n| !n.is_empty())
            // ALLOC: one slice a named node, bounded by the request line.
            .collect();
        let local = self.node_id.as_str();
        let forward = self.forward.get();
        let members = forward.map(|f| (f.members(), f.now_millis()));
        // ALLOC: one entry a lease-listed node, bounded by the cluster's nodes.
        let mut chosen: Vec<Chosen> = Vec::new();
        for lease in members.iter().flat_map(|(m, now)| {
            m.iter()
                .filter(move |l| l.node_id == local || !l.is_expired_at(*now))
        }) {
            if !lease.revoked && picks(&nodes, &lease.node_id, lease.display_name(), local) {
                chosen.push(Chosen {
                    // ALLOC: as above.
                    id: lease.node_id.clone(),
                    // ALLOC: as above.
                    name: lease.display_name().to_owned(),
                });
            }
        }
        if !chosen.iter().any(|c| c.id == local) && picks(&nodes, local, local, local) {
            chosen.push(Chosen {
                // ALLOC: this node's id, once a request.
                id: local.to_owned(),
                // ALLOC: as above.
                name: local.to_owned(),
            });
        }
        chosen.sort_by(|a, b| a.id.cmp(&b.id));
        // The answers and the body copied from them: twice the most every node may send.
        let _held = match &self.budget {
            Some(budget) => Some(
                budget.try_reserve(
                    Pool::RequestBodies,
                    chosen
                        .len()
                        .saturating_mul(MAX_CERTS_BODY)
                        .saturating_mul(2),
                )?,
            ),
            None => None,
        };
        let started = Instant::now();
        // ALLOC: one answer a chosen node, each at most MAX_CERTS_BODY, reserved above.
        let mut answers: Vec<Option<Result<String, String>>> = Vec::with_capacity(chosen.len());
        // ALLOC: one index a peer, bounded by the chosen nodes.
        let mut peers: Vec<usize> = Vec::with_capacity(chosen.len());
        for (i, c) in chosen.iter().enumerate() {
            if c.id == local {
                answers.push(Some(Ok(self.local_body(cert_type))));
            } else {
                answers.push(None);
                peers.push(i);
            }
        }
        for chunk in peers.chunks(FANOUT) {
            let left = overall.saturating_sub(started.elapsed());
            let asked: Vec<Result<String, String>> = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|&i| {
                        let id = chosen.get(i).map_or("", |c| c.id.as_str());
                        scope.spawn(move || ask(forward, id, cert_type, left))
                    })
                    // ALLOC: one handle a peer in the chunk, at most FANOUT.
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join()
                            // ALLOC: error text, on a panicked call only.
                            .unwrap_or_else(|_| Err("the call panicked".to_owned()))
                    })
                    // ALLOC: one answer a peer in the chunk, at most FANOUT.
                    .collect()
            });
            for (&i, answer) in chunk.iter().zip(asked) {
                if let Some(slot) = answers.get_mut(i) {
                    *slot = Some(answer);
                }
            }
        }
        let answers: Vec<Result<String, String>> = answers
            .into_iter()
            // ALLOC: error text, only for a slot never filled, which cannot happen.
            .map(|a| a.unwrap_or_else(|| Err("not asked".to_owned())))
            // ALLOC: the answers moved, not copied: the same reservation.
            .collect();
        Ok(self.render(&chosen, &answers))
    }

    fn render(&self, chosen: &[Chosen], answers: &[Result<String, String>]) -> String {
        let failed = answers.iter().filter(|a| a.is_err()).count();
        let total = chosen.len();
        // ALLOC: the body, bounded by the chosen nodes and MAX_CERTS_BODY each.
        let mut out = format!(
            r#"{{"_nodes":{{"total":{total},"successful":{},"failed":{failed}"#,
            total.saturating_sub(failed)
        );
        if failed > 0 {
            out.push_str(r#","failures":["#);
            let mut first = true;
            for (c, a) in chosen.iter().zip(answers) {
                let Err(reason) = a else { continue };
                if !first {
                    out.push(',');
                }
                first = false;
                out.push_str(r#"{"type":"failed_node_exception","reason":"#);
                // ALLOC: one reason a failed node.
                write_str(&mut out, &format!("Failed node [{}]", c.id));
                out.push_str(r#","node_id":"#);
                write_str(&mut out, &c.id);
                out.push_str(r#","caused_by":{"type":"exception","reason":"#);
                write_str(&mut out, reason);
                out.push_str("}}");
            }
            out.push(']');
        }
        out.push_str(r#"},"cluster_name":"#);
        write_str(&mut out, &self.cluster);
        out.push_str(r#","nodes":{"#);
        let mut first = true;
        for (c, a) in chosen.iter().zip(answers) {
            let Ok(body) = a else { continue };
            if !first {
                out.push(',');
            }
            first = false;
            write_str(&mut out, &c.id);
            out.push_str(r#":{"name":"#);
            write_str(&mut out, &c.name);
            out.push_str(r#","certificates":"#);
            out.push_str(body);
            out.push('}');
        }
        out.push_str("}}");
        out
    }
}
