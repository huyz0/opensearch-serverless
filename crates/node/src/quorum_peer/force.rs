//! `POST /_serverless/quorum_log/{node}/_close_open_epochs`: closes the
//! open quorum log epochs of a node that is gone, without a seal quorum
//! where one cannot form, on an operator's word
//! (docs/specs/ebs-quorum-force-close).
//!
//! It needs `accept_data_loss=true`. `lost` names, comma separated, the
//! replicas known gone whose silence then counts; one answering with
//! another incarnation needs no naming. A node whose lease is live is
//! refused with 409: a writer still running may append to the replicas
//! that did not answer. Each epoch first tries an ordinary close.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};
use oss_writer::log::quorum::{CloseConfig, Closed, Force, LogPeer, force_close_epoch};

/// The route's path.
const PATH: &str = "/_serverless/quorum_log/{node}/_close_open_epochs";
/// The most replicas `lost` may name.
const MAX_LOST: usize = 8;

/// Whether a node's lease is live now.
pub type LiveLease = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// What the route closes epochs with.
pub struct QuorumForce {
    state: Arc<dyn StateStore>,
    base: String,
    link: Arc<dyn LogPeer>,
    seal_timeout: Box<dyn Fn() -> Duration + Send + Sync>,
    live: LiveLease,
}

/// Where boot puts the closer once the node runs a quorum log.
pub type ForceSlot = Arc<OnceLock<Arc<QuorumForce>>>;

impl QuorumForce {
    /// A closer over the registers under `base` in `state` and the peers
    /// over `link`, sealing within `seal_timeout`, refusing a node `live`
    /// says is live.
    #[must_use]
    pub fn new(
        (state, base): (Arc<dyn StateStore>, &str),
        link: Arc<dyn LogPeer>,
        seal_timeout: Box<dyn Fn() -> Duration + Send + Sync>,
        live: LiveLease,
    ) -> Self {
        Self {
            state,
            // ALLOC: one key prefix, once a node.
            base: base.to_owned(),
            link,
            seal_timeout,
            live,
        }
    }

    /// Closes `node`'s open epochs, oldest first, stopping at the first that
    /// stays open; each epoch's outcome as a JSON object, and whether every
    /// open epoch closed.
    fn close_open(&self, node: &str, force: &Force) -> Result<(String, bool), RestError> {
        if (self.live)(node) {
            // ALLOC: one refusal's reason, once a refused call.
            return Err(refuse(
                409,
                "illegal_state_exception",
                &format!("node [{node}] holds a live lease: it may still write; stop it first"),
            ));
        }
        let register = Ensembles::new(self.state.as_ref(), &self.base, node)
            .map_err(|e| refuse(400, "illegal_argument_exception", &e.to_string()))?;
        let read = register
            .read()
            .map_err(|e| refuse(503, "unavailable_exception", &e.to_string()))?;
        // ALLOC: one epoch number an open epoch, at most the register's bound.
        let mut open: Vec<u64> = read
            .ensemble
            .epochs
            .iter()
            .filter(|e| e.state == EnsembleState::Open)
            .map(|e| e.epoch)
            .collect();
        open.sort_unstable();
        let config = CloseConfig {
            seal_timeout: (self.seal_timeout)(),
        };
        // ALLOC: one object an open epoch, at most the register's bound.
        let mut out = Vec::with_capacity(open.len());
        let mut all = true;
        for epoch in open {
            match force_close_epoch(&register, &self.link, (node, epoch), config, force) {
                Ok(closed) => {
                    log_closed(node, epoch, &closed);
                    out.push(answer(epoch, &closed));
                }
                Err(e) => {
                    oss_obs::warn!(
                        "quorum log epoch left open",
                        writer = node,
                        epoch = epoch,
                        why = &e.to_string()
                    );
                    out.push(format!(
                        r#"{{"epoch":{epoch},"closed":false,"reason":{}}}"#,
                        serde_json::Value::String(e.to_string())
                    ));
                    all = false;
                    break;
                }
            }
        }
        let body = format!(
            r#"{{"node":{},"epochs":[{}]}}"#,
            serde_json::Value::String(node.to_owned()),
            out.join(",")
        );
        Ok((body, all))
    }
}

fn log_closed(node: &str, epoch: u64, closed: &Closed) {
    if closed.forced {
        oss_obs::warn!(
            "quorum log epoch closed without a seal quorum",
            writer = node,
            epoch = epoch,
            last = closed
                .last
                .map_or(-1, |l| i64::try_from(l).unwrap_or(i64::MAX)),
            answered = closed.answered,
            own_copy = closed.own_copy,
            wrong_incarnation = closed.wrong_incarnation
        );
    }
}

fn answer(epoch: u64, closed: &Closed) -> String {
    let last = closed
        .last
        .map_or_else(|| "null".to_owned(), |l| l.to_string());
    format!(
        r#"{{"epoch":{epoch},"closed":true,"last":{last},"forced":{},"answered":{},"own_copy":{},"wrong_incarnation":{},"possibly_lossy":{}}}"#,
        closed.forced,
        closed.answered,
        closed.own_copy,
        closed.wrong_incarnation,
        closed.forced && !closed.own_copy
    )
}

fn refuse(status: u16, kind: &'static str, reason: &str) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

/// The replicas `lost` names.
fn lost(req: &Request<'_>) -> Result<Vec<String>, RestError> {
    let Some(list) = req.param("lost") else {
        return Ok(Vec::new());
    };
    // ALLOC: at most MAX_LOST names, checked below.
    let names: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    if names.len() > MAX_LOST {
        // ALLOC: one refusal's reason, once a refused call.
        return Err(refuse(
            400,
            "illegal_argument_exception",
            &format!("lost names at most {MAX_LOST} replicas"),
        ));
    }
    Ok(names)
}

fn handle(slot: &ForceSlot, req: &Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let Some(force) = slot.get() else {
        return Err(refuse(
            503,
            "illegal_state_exception",
            "this node runs no quorum write log",
        ));
    };
    if req.param("accept_data_loss").as_deref() != Some("true") {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            "closing an epoch without a seal quorum may lose acknowledged writes: \
             pass accept_data_loss=true",
        ));
    }
    let node = req
        .path_param("node")
        .ok_or_else(|| refuse(400, "illegal_argument_exception", "no node named"))?;
    let (body, all) = force.close_open(
        &node,
        &Force {
            lost: lost(req)?,
            own: None,
        },
    )?;
    // 409 while an epoch stays open: the body says which and why.
    resp.send(if all { 200 } else { 409 }, JSON, body.as_bytes())
}

/// Mounts the route on `router` and returns it with the slot boot fills.
///
/// # Errors
/// The route registered twice.
pub fn mount(router: Router) -> Result<(Router, ForceSlot), RouteError> {
    let slot: ForceSlot = Arc::default();
    let held = Arc::clone(&slot);
    let router = router.route(
        Method::Post,
        PATH,
        &["accept_data_loss", "lost"],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| handle(&held, req, resp),
    )?;
    Ok((router, slot))
}

#[cfg(test)]
mod tests {
    use oss_quorum_log::{ReadAnswer, ReadRange, Refusal, Run, RunAnswer, Sealed};
    use oss_writer::log::quorum::PeerError;

    use super::*;

    /// A link no call should reach.
    struct NoPeers;

    impl LogPeer for NoPeers {
        fn incarnation(&self, _: &str) -> Result<[u8; 16], PeerError> {
            Err(PeerError::Off)
        }
        fn append_run(&self, _: &str, _: &Run<'_>) -> Result<RunAnswer, PeerError> {
            Err(PeerError::Off)
        }
        fn seal(&self, _: &str, _: &str, _: u64) -> Result<Result<Sealed, Refusal>, PeerError> {
            Err(PeerError::Off)
        }
        fn read(
            &self,
            _: &str,
            _: &ReadRange<'_>,
            _: Option<[u8; 16]>,
            _: &mut Vec<u8>,
        ) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
            Err(PeerError::Off)
        }
        fn recover_run(&self, _: &str, _: &Run<'_>) -> Result<RunAnswer, PeerError> {
            Err(PeerError::Off)
        }
    }

    fn closer(live: bool) -> QuorumForce {
        QuorumForce::new(
            (Arc::new(oss_blob::MemState::new(1 << 16)), "t/"),
            Arc::new(NoPeers),
            Box::new(|| Duration::from_millis(10)),
            Box::new(move |_: &str| live),
        )
    }

    // docs/specs/ebs-quorum-force-close AC-3
    #[test]
    fn a_node_with_a_live_lease_is_refused_and_one_with_nothing_open_closes_nothing() {
        let refused = closer(true).close_open("w", &Force::default());
        assert_eq!(refused.err().map(|e| e.status()), Some(409));
        let none = closer(false).close_open("w", &Force::default()).unwrap();
        assert_eq!(none, (r#"{"node":"w","epochs":[]}"#.to_owned(), true));
    }

    // docs/specs/ebs-quorum-force-close AC-8
    #[test]
    fn an_answer_says_whether_acked_entries_may_be_lost() {
        let peer = Closed {
            last: Some(7),
            forced: true,
            answered: 1,
            wrong_incarnation: 1,
            ..Closed::default()
        };
        assert_eq!(
            answer(3, &peer),
            r#"{"epoch":3,"closed":true,"last":7,"forced":true,"answered":1,"own_copy":false,"wrong_incarnation":1,"possibly_lossy":true}"#
        );
        let own = Closed {
            own_copy: true,
            ..peer
        };
        assert!(answer(3, &own).ends_with(r#""possibly_lossy":false}"#));
        assert!(answer(3, &Closed::default()).contains(r#""last":null"#));
    }
}
