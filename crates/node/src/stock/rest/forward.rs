//! Forwarding a request the member does not answer to a Java node over
//! HTTP, through the relay the plugin proxy uses, and the Java node's answer
//! back unchanged: the cluster's own REST layer, plugins and security
//! included, sees the request as a client sent it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_rest::{Exception, Request, Response, RestError};

use super::upstreams::Upstreams;
use super::{Forward, Make, Prepare, Waiters};
use crate::plugin_proxy::relay::{self, Failed};

/// The wait for the answer's head and for each read after. A Java request
/// that waits (`wait_for_*`, a long `timeout`) holds its answer back this
/// long at most.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(300);
/// The wait for a connect: a node that does not take one this soon is
/// passed over, and skipped for [`SKIP`].
const CONNECT: Duration = Duration::from_secs(3);
/// How long a node that did not take a connect is tried only after the
/// others.
const SKIP: Duration = Duration::from_secs(5);

/// Forwards to the Java nodes [`Upstreams`] knows.
pub(crate) struct Relay {
    upstreams: Arc<Upstreams>,
    agent: ureq::Agent,
    in_flight: Waiters,
    /// Until when each node that refused a connect is tried last.
    down: Mutex<BTreeMap<String, Instant>>,
}

impl Relay {
    /// A relay over `upstreams`, forwarding at most `max_in_flight`
    /// requests at once.
    pub(crate) fn new(upstreams: Arc<Upstreams>, max_in_flight: usize) -> Self {
        Self {
            upstreams,
            agent: relay::agent(CONNECT, TIMEOUT),
            in_flight: Waiters::named(max_in_flight, "forwarded requests"),
            down: Mutex::new(BTreeMap::new()),
        }
    }

    /// As [`Relay::new`], every `https` request over TLS with `tls`.
    pub(crate) fn over_tls(
        upstreams: Arc<Upstreams>,
        max_in_flight: usize,
        tls: Arc<rustls::ClientConfig>,
    ) -> Self {
        Self {
            agent: relay::agent_over(CONNECT, TIMEOUT, super::https::Tls(tls)),
            ..Self::new(upstreams, max_in_flight)
        }
    }

    /// As [`Relay::new`], waiting `timeout` for an answer.
    #[cfg(test)]
    pub(crate) fn waiting(
        upstreams: Arc<Upstreams>,
        max_in_flight: usize,
        timeout: Duration,
    ) -> Self {
        Self {
            agent: relay::agent(CONNECT, timeout),
            ..Self::new(upstreams, max_in_flight)
        }
    }

    /// The nodes to try, in turn from a rotating start, those that refused
    /// a connect lately last; `ahead`, when up, before the others.
    fn order<'k>(&self, bases: &'k [String], ahead: Option<&str>) -> Vec<&'k str> {
        let n = bases.len();
        let first = self.upstreams.turn().checked_rem(n).unwrap_or(0);
        let now = Instant::now();
        let mut down = self.down.lock().unwrap_or_else(PoisonError::into_inner);
        down.retain(|_, until| *until > now);
        // ALLOC: one entry a Java node serving HTTP, a forwarded request.
        let (mut up, late): (Vec<&str>, Vec<&str>) = (0..n)
            .map(|i| bases[first.saturating_add(i).checked_rem(n).unwrap_or(0)].as_str())
            .partition(|base| !down.contains_key(*base));
        if let Some(at) = ahead.and_then(|f| up.iter().position(|b| *b == f)) {
            up[..=at].rotate_right(1);
        }
        up.extend(late);
        up
    }

    fn passed_over(&self, base: &str) {
        let until = super::deadline(SKIP);
        // ALLOC: one entry a node that refused a connect, pruned once past.
        self.down
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(base.to_owned(), until);
    }
}

impl Forward for Relay {
    fn forward(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let known = self.ready(req)?;
        let _permit = self.in_flight.hold()?;
        let declared = req.body().declared_length();
        if declared.is_some_and(|n| n > known.max_body) {
            return Err(RestError::too_large());
        }
        // ALLOC: one chunk buffer a forwarded request, CHUNK bytes, reserved first.
        req.body().reserve(relay::CHUNK)?;
        self.each(&known.bases, resp, |base| {
            let sent = relay::send(&self.agent, base, req, declared, known.max_body);
            // Nothing was sent: the next node may take it.
            (sent, req.body().bytes_read() == 0)
        })
    }

    fn forward_after(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        read: Vec<u8>,
    ) -> Result<(), RestError> {
        let known = self.ready(req)?;
        let _permit = self.in_flight.hold()?;
        // ALLOC: one chunk buffer, and one copy of what was read a node tried, reserved first.
        req.body()
            .reserve(relay::CHUNK.saturating_add(read.len()))?;
        let start = req.body().bytes_read();
        self.each(&known.bases, resp, |base| {
            // ALLOC: the bytes read, at most create::MAX_BODY, reserved above; one copy at a time.
            let again = (read.clone(), None);
            let sent = relay::send_after(&self.agent, base, req, again, known.max_body);
            // Nothing more of the body was read: the next node may take it.
            (sent, req.body().bytes_read() == start)
        })
    }

    fn forward_made(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        most: usize,
        make: Make<'_>,
    ) -> Result<(), RestError> {
        let known = self.ready(req)?;
        let _permit = self.in_flight.hold()?;
        let over = |n: usize| u64::try_from(n).unwrap_or(u64::MAX) > known.max_body;
        if over(most) {
            return Err(RestError::too_large());
        }
        let body = make()?;
        if over(body.len()) {
            return Err(RestError::too_large());
        }
        // ALLOC: one chunk buffer a forwarded request, CHUNK bytes, reserved first.
        req.body().reserve(relay::CHUNK)?;
        self.each(&known.bases, resp, |base| {
            // A failed connect sent nothing.
            (relay::send_bytes(&self.agent, base, req, &body), true)
        })
    }

    fn forward_probed(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        most: usize,
        prepare: Prepare<'_>,
    ) -> Result<(), RestError> {
        let known = self.ready(req)?;
        let _permit = self.in_flight.hold()?;
        let over = |n: usize| u64::try_from(n).unwrap_or(u64::MAX) > known.max_body;
        if over(most) {
            return Err(RestError::too_large());
        }
        let super::Probed {
            probe,
            passed,
            then,
            first,
        } = prepare()?;
        if over(probe.len()) {
            return Err(RestError::too_large());
        }
        // ALLOC: one chunk buffer and the probe's answer read here, reserved first.
        req.body()
            .reserve(relay::CHUNK.saturating_add(PROBE_ANSWER).saturating_add(1))?;
        let mut chunk = vec![0u8; relay::CHUNK];
        let query = probe_query(req.raw_query());
        let mut last = String::new();
        for base in self.order(&known.bases, first.as_deref()) {
            let answer = match relay::send_for_reading(&self.agent, base, req, &query, &probe) {
                Ok(answer) => answer,
                Err(Failed::Connect(e)) => {
                    self.passed_over(base);
                    last = e;
                    continue;
                }
                Err(e) => return Err(failed(e)),
            };
            let peeked = relay::peek(answer, PROBE_ANSWER)?;
            if !(peeked.whole && passed(peeked.parts.status.as_u16(), &peeked.read)) {
                // Java's own refusal (401, 403, a bad setting...), as it gave it.
                return relay::relay_peeked(peeked, resp, &mut chunk);
            }
            // Neither the probe nor its answer is held while the body is made.
            drop((peeked, probe));
            let body = then()?;
            if over(body.len()) {
                return Err(RestError::too_large());
            }
            // The node that judged the probe takes the request itself.
            return match relay::send_bytes(&self.agent, base, req, &body) {
                Ok(answer) => relay::relay(answer, resp, &mut chunk),
                Err(Failed::Connect(e)) => Err(bad_gateway(&e)),
                Err(e) => Err(failed(e)),
            };
        }
        Err(unavailable(&format!(
            "no Java node took the request: {last}"
        )))
    }
}

/// The most bytes of a probe's answer read to judge it: Java's refusal of
/// an unknown setting is about 600 bytes; a larger answer is not that one.
pub(crate) const PROBE_ANSWER: usize = 16 << 10;

/// The query a probe is sent with: of the client's, only the wait for the
/// manager, so nothing else (`filter_path`, `format`, `pretty`,
/// `error_trace`) shapes the answer read here.
fn probe_query(query: &str) -> String {
    // ALLOC: at most the client's query, once a probe.
    query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("");
            key == "cluster_manager_timeout" || key == "master_timeout"
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// What a relay failure other than a connect answers.
fn failed(e: Failed) -> RestError {
    match e {
        Failed::Connect(e) | Failed::Other(e) => bad_gateway(&e),
        Failed::Target(e) => {
            RestError::exception(400, Exception::new("illegal_argument_exception", e))
        }
        Failed::TooLarge => RestError::too_large(),
        Failed::Timeout => RestError::exception(
            504,
            Exception::new(
                "stock_forward_timeout_exception",
                "the Java node did not answer in time",
            ),
        ),
    }
}

impl Relay {
    /// What is known of the Java nodes, once a request may go to one.
    fn ready(&self, req: &Request<'_>) -> Result<Arc<super::upstreams::Known>, RestError> {
        let known = self.upstreams.known().ok_or_else(|| {
            unavailable("no Java node has said where it serves HTTP yet; retry shortly")
        })?;
        if known.bases.is_empty() {
            return Err(unavailable("no Java node of the cluster serves HTTP"));
        }
        check_target(req.raw_path(), req.raw_query())?;
        Ok(known)
    }

    /// Tries each node in turn with `send`, which says whether a failed
    /// connect left the request for the next node, and relays the first
    /// answer.
    fn each(
        &self,
        bases: &[String],
        resp: &mut Response<'_>,
        mut send: impl FnMut(&str) -> (Result<relay::Answer, Failed>, bool),
    ) -> Result<(), RestError> {
        // ALLOC: one chunk buffer a forwarded request, CHUNK bytes, reserved by the caller.
        let mut chunk = vec![0u8; relay::CHUNK];
        let mut last = String::new();
        for base in self.order(bases, None) {
            match send(base) {
                (Ok(answer), _) => return relay::relay(answer, resp, &mut chunk),
                (Err(Failed::Connect(e)), true) => {
                    self.passed_over(base);
                    last = e;
                }
                (Err(e), _) => return Err(failed(e)),
            }
        }
        Err(unavailable(&format!(
            "no Java node took the request: {last}"
        )))
    }
}

/// Refuses a path or query with control characters, which could split the
/// request sent on. Every other target goes to the Java node as sent: it
/// is the cluster's own REST layer, and judges the path itself.
fn check_target(path: &str, query: &str) -> Result<(), RestError> {
    let control = |s: &str| s.bytes().any(|b| b < 0x20 || b == 0x7f);
    if control(path) || control(query) {
        return Err(RestError::exception(
            400,
            Exception::new(
                "illegal_argument_exception",
                "the request target holds control characters",
            ),
        ));
    }
    Ok(())
}

/// The named 503 for a request no Java node can take now.
pub(crate) fn unavailable(why: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        503,
        Exception::new("stock_forward_unavailable_exception", why.to_owned()),
    )
}

fn bad_gateway(why: &str) -> RestError {
    // ALLOC: error path; one message.
    RestError::exception(
        502,
        Exception::new(
            "stock_forward_failed_exception",
            format!("forwarding to the Java node failed: {why}"),
        ),
    )
}

#[cfg(test)]
#[path = "forward_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "probe_tests.rs"]
mod probe_tests;

#[cfg(test)]
#[path = "https_tests.rs"]
mod https_tests;
