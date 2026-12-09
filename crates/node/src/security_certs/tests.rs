//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::{Condvar, Mutex};

use oss_format::NodeLease;

use super::*;
use crate::forward::ForwardError;
use std::time::{Duration, Instant};

fn entry(subject: &str, key: bool) -> CertEntry {
    CertEntry {
        subject_dn: Some(subject.to_owned()),
        issuer_dn: None,
        san: "[[2, a.example]]".to_owned(),
        serial_number: "42".to_owned(),
        not_before: "2026-01-01T00:00:00Z".to_owned(),
        not_after: "2027-01-01T00:00:00Z".to_owned(),
        has_private_key: key,
    }
}

// docs/specs/security-parity AC-63
#[test]
fn a_node_lists_its_http_certificates_as_stock_writes_them() {
    let certs = Certificates::new("n1", "c");
    assert_eq!(
        certs.local_body(CertType::All),
        r#"{"http":[],"transport":[],"transport_client":[]}"#,
        "no edge TLS: every list empty"
    );
    certs.set_http(vec![entry("CN=ca", false), entry("CN=node", true)]);
    assert_eq!(
        certs.local_body(CertType::Http),
        concat!(
            r#"{"http":[{"format":"pem","alias":null,"subject_dn":"CN=ca","san":"[[2, a.example]]","#,
            r#""serial_number":"42","issuer_dn":null,"has_private_key":false,"#,
            r#""not_after":"2027-01-01T00:00:00Z","not_before":"2026-01-01T00:00:00Z"},"#,
            r#"{"format":"pem","alias":null,"subject_dn":"CN=node","san":"[[2, a.example]]","#,
            r#""serial_number":"42","issuer_dn":null,"has_private_key":true,"#,
            r#""not_after":"2027-01-01T00:00:00Z","not_before":"2026-01-01T00:00:00Z"}]}"#
        )
    );
    assert_eq!(certs.local_body(CertType::Transport), r#"{"transport":[]}"#);
    assert_eq!(
        certs.local_body(CertType::TransportClient),
        r#"{"transport_client":[]}"#
    );
}

// docs/specs/security-parity AC-64
#[test]
fn ssl_certs_lists_only_the_key_material_or_says_the_keystore_is_missing() {
    let certs = Certificates::new("n1", "c");
    assert_eq!(
        certs.ssl_certs(),
        r#"{"status":"BAD_REQUEST","message":"keystore is not initialized"}"#
    );
    certs.set_http(vec![entry("CN=ca", false), entry("CN=node", true)]);
    assert_eq!(
        certs.ssl_certs(),
        concat!(
            r#"{"http_certificates_list":[{"issuer_dn":null,"subject_dn":"CN=node","#,
            r#""san":"[[2, a.example]]","not_before":"2026-01-01T00:00:00Z","#,
            r#""not_after":"2027-01-01T00:00:00Z"}],"transport_certificates_list":null}"#
        )
    );
}

/// Peers answering from a table: `Some(body)` answers, `None` fails.
struct Peers {
    leases: Vec<NodeLease>,
    answers: Vec<(&'static str, Option<&'static str>)>,
    asked: Mutex<Vec<(String, Duration)>>,
}

impl CertSend for Peers {
    fn members(&self) -> Arc<[NodeLease]> {
        self.leases.clone().into()
    }

    fn now_millis(&self) -> i64 {
        NOW
    }

    fn call(
        &self,
        node_id: &str,
        cert_type: CertType,
        timeout: Duration,
    ) -> Result<String, ForwardError> {
        assert_eq!(cert_type, CertType::Http);
        self.asked
            .lock()
            .expect("lock")
            .push((node_id.to_owned(), timeout));
        match self.answers.iter().find(|(id, _)| *id == node_id) {
            Some((_, Some(body))) => Ok((*body).to_owned()),
            _ => Err(ForwardError::BadAnswer),
        }
    }
}

fn certs_gather(
    certs: &Certificates,
    nodes: Option<&str>,
    cert_type: CertType,
    overall: Duration,
) -> String {
    certs.gather(nodes, cert_type, overall).expect("fits")
}

fn rig(answers: Vec<(&'static str, Option<&'static str>)>) -> (Certificates, Arc<Peers>) {
    let mut leases: Vec<NodeLease> = ["n1", "n2", "n3", "n4", "n5"]
        .iter()
        .map(|id| NodeLease::new(id, "e", "127.0.0.1:1", i64::MAX))
        .collect();
    leases[1].name = Some("second".to_owned());
    leases[3].revoked = true;
    leases[4].expires_at_millis = NOW;
    // This node's own lease may lapse while it runs; it still answers for itself.
    leases[0].expires_at_millis = NOW - 1;
    let peers = Arc::new(Peers {
        leases,
        answers,
        asked: Mutex::new(Vec::new()),
    });
    let certs = Certificates::new("n1", "cluster-a");
    certs.set_forward(Arc::clone(&peers) as Arc<dyn CertSend>);
    (certs, peers)
}

// docs/specs/security-parity AC-62
#[test]
fn every_live_node_is_asked_and_one_that_fails_is_counted_and_listed() {
    let (certs, peers) = rig(vec![("n2", Some(r#"{"http":[]}"#)), ("n3", None)]);
    let body = certs_gather(&certs, None, CertType::Http, Duration::from_secs(10));
    assert_eq!(
        body,
        concat!(
            r#"{"_nodes":{"total":3,"successful":2,"failed":1,"failures":[{"type":"failed_node_exception","#,
            r#""reason":"Failed node [n3]","node_id":"n3","caused_by":{"type":"exception","#,
            r#""reason":"the owner's answer did not decode"}}]},"cluster_name":"cluster-a","nodes":{"#,
            r#""n1":{"name":"n1","certificates":{"http":[]}},"#,
            r#""n2":{"name":"second","certificates":{"http":[]}}}}"#
        )
    );
    let mut asked: Vec<String> = peers
        .asked
        .lock()
        .expect("lock")
        .iter()
        .map(|(id, t)| {
            assert!(
                *t <= fanout::PER_NODE,
                "one peer waits at most the per-node bound"
            );
            id.clone()
        })
        .collect();
    asked.sort();
    assert_eq!(
        asked,
        ["n2", "n3"],
        "never itself, never a revoked or expired lease"
    );
}

/// The lease clock's time the fake peers report.
const NOW: i64 = 1_000;

// docs/specs/security-parity AC-62
#[test]
fn a_selection_by_local_id_or_name_asks_only_those_nodes() {
    let (certs, peers) = rig(vec![("n2", Some(r#"{"http":[]}"#))]);
    let local = certs_gather(
        &certs,
        Some("_local"),
        CertType::Http,
        Duration::from_secs(10),
    );
    assert!(local.starts_with(r#"{"_nodes":{"total":1,"successful":1,"failed":0},"#));
    assert!(
        peers.asked.lock().expect("lock").is_empty(),
        "_local sends nothing"
    );
    let own = certs_gather(&certs, Some("n1"), CertType::Http, Duration::from_secs(10));
    assert_eq!(own, local, "the node's own id sends nothing either");
    assert!(peers.asked.lock().expect("lock").is_empty());
    let named = certs_gather(
        &certs,
        Some("second, nX"),
        CertType::Http,
        Duration::from_secs(10),
    );
    assert!(
        named.starts_with(r#"{"_nodes":{"total":1,"successful":1,"failed":0},"#),
        "{named}"
    );
    assert!(named.contains(r#""n2":{"name":"second""#));
    let all = certs_gather(
        &certs,
        Some("_all"),
        CertType::Http,
        Duration::from_secs(10),
    );
    assert!(all.contains(r#""total":3"#), "{all}");
    let star = certs_gather(&certs, Some("*"), CertType::Http, Duration::from_secs(10));
    assert!(star.contains(r#""total":3"#), "{star}");
    let none = certs_gather(
        &certs,
        Some("n4,n5"),
        CertType::Http,
        Duration::from_secs(10),
    );
    assert!(
        none.starts_with(r#"{"_nodes":{"total":0,"successful":0,"failed":0},"#),
        "{none}"
    );
}

// docs/specs/security-parity AC-62
#[test]
fn past_the_overall_deadline_a_peer_is_not_asked_and_counts_as_failed() {
    let (certs, peers) = rig(vec![("n2", Some(r#"{"http":[]}"#))]);
    let body = certs_gather(&certs, None, CertType::Http, Duration::ZERO);
    assert!(
        body.contains(r#""total":3,"successful":1,"failed":2"#),
        "{body}"
    );
    assert!(body.contains(r#""reason":"timed out""#), "{body}");
    assert!(
        body.contains(r#""n1":{"name":"n1""#),
        "this node still answers"
    );
    assert!(peers.asked.lock().expect("lock").is_empty());
}

// docs/specs/security-parity AC-62
#[test]
fn without_a_forwarder_only_this_node_is_listed() {
    let certs = Certificates::new("n1", "c");
    assert_eq!(
        certs_gather(&certs, None, CertType::Transport, Duration::from_secs(1)),
        r#"{"_nodes":{"total":1,"successful":1,"failed":0},"cluster_name":"c","nodes":{"n1":{"name":"n1","certificates":{"transport":[]}}}}"#
    );
}

// docs/specs/security-parity AC-62
#[test]
fn a_peer_answer_must_be_one_json_object() {
    let wire = |body: &str| {
        let mut buf = Vec::new();
        oss_transport::actions::security_certs::write_answer(
            body,
            &mut Output::new(&mut buf, 1 << 20),
        )
        .expect("write");
        buf
    };
    assert_eq!(
        read_peer(&wire(r#"{"http":[]}"#)).as_deref(),
        Some(r#"{"http":[]}"#)
    );
    assert_eq!(read_peer(&wire(r#"[1]"#)), None);
    assert_eq!(read_peer(&wire(r#"{"http":"#)), None);
    assert_eq!(read_peer(&[]), None);
}

// docs/specs/security-parity AC-62
#[test]
fn the_handler_answers_from_the_view_and_refuses_a_bad_request() {
    use oss_transport::frame::VariableHeader;
    use oss_transport::version::WireVersion;
    let certs = Arc::new(Certificates::new("n1", "c"));
    certs.set_http(vec![entry("CN=node", true)]);
    let handler = CertsHandler(Arc::clone(&certs));
    let variable = VariableHeader::default();
    let ask = |message: &[u8]| {
        let request = Request {
            action: oss_transport::actions::security_certs::CERTS_ACTION,
            variable: &variable,
            message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 1 << 20))
            .map(|()| read_peer(&sink))
    };
    assert_eq!(
        ask(&[1]).expect("answers"),
        Some(certs.local_body(CertType::Http))
    );
    assert!(ask(&[9]).is_err(), "an unknown type");
}

/// Peers that each take `delay` to answer, counting how many are asked at once.
///
/// With `hold` set to `(chunk, total)`, a call does not answer until all `total` were asked or a
/// one-second grace after `chunk` calls were first in flight together, so the most seen at once does
/// not depend on how fast threads start.
struct Slow {
    leases: Vec<NodeLease>,
    delay: Duration,
    hold: Option<(usize, usize)>,
    /// In flight, the most in flight at once, how many were asked, and when `chunk` were first
    /// in flight together.
    now: Mutex<(usize, usize, usize, Option<Instant>)>,
    moved: Condvar,
    asked: Mutex<Vec<Duration>>,
}

impl CertSend for Slow {
    fn members(&self) -> Arc<[NodeLease]> {
        self.leases.clone().into()
    }

    fn now_millis(&self) -> i64 {
        NOW
    }

    fn call(
        &self,
        _node_id: &str,
        _cert_type: CertType,
        timeout: Duration,
    ) -> Result<String, ForwardError> {
        self.asked.lock().expect("lock").push(timeout);
        {
            let mut n = self.now.lock().expect("lock");
            n.0 = n.0.saturating_add(1);
            n.1 = n.1.max(n.0);
            n.2 = n.2.saturating_add(1);
            self.moved.notify_all();
            if let Some((chunk, total)) = self.hold {
                // A call answers once every call was asked, or a grace period after `chunk`
                // were first in flight together. A correct fan-out is never held past its grace
                // and always shows exactly `chunk` together; a narrower one never starts the
                // grace and fails at the ten-second cap. A wider one is seen when its extra calls
                // start within the grace, so detection of that one depends on timing (it can
                // only pass wrongly on a very loaded machine, never fail wrongly). The call that
                // completes the chunk is the one that starts the grace.
                if n.1 >= chunk && n.3.is_none() {
                    n.3 = Some(Instant::now());
                }
                let started = Instant::now();
                while n.2 < total
                    && n.3
                        .is_none_or(|full| full.elapsed() < Duration::from_secs(1))
                    && started.elapsed() < Duration::from_secs(10)
                {
                    n = self
                        .moved
                        .wait_timeout(n, Duration::from_millis(10))
                        .expect("lock")
                        .0;
                }
            }
        }
        std::thread::sleep(self.delay);
        let mut n = self.now.lock().expect("lock");
        n.0 = n.0.saturating_sub(1);
        Ok(r#"{"http":[]}"#.to_owned())
    }
}

fn slow(peers: usize, delay: Duration) -> (Certificates, Arc<Slow>) {
    slow_held(peers, delay, None)
}

fn slow_held(
    peers: usize,
    delay: Duration,
    hold: Option<(usize, usize)>,
) -> (Certificates, Arc<Slow>) {
    let leases = (0..=peers)
        .map(|i| NodeLease::new(&format!("n{i:02}"), "e", "127.0.0.1:1", i64::MAX))
        .collect();
    let slow = Arc::new(Slow {
        leases,
        delay,
        hold,
        now: Mutex::new((0, 0, 0, None)),
        moved: Condvar::new(),
        asked: Mutex::new(Vec::new()),
    });
    let certs = Certificates::new("n00", "c");
    certs.set_forward(Arc::clone(&slow) as Arc<dyn CertSend>);
    (certs, slow)
}

// docs/specs/security-parity AC-62
#[test]
fn peers_are_asked_a_chunk_at_a_time_each_within_what_is_left() {
    // Each call waits for the rest of its chunk, so a full chunk is always seen together.
    let (certs, slow) = slow_held(40, Duration::ZERO, Some((fanout::FANOUT, 40)));
    let body = certs_gather(&certs, None, CertType::Http, Duration::from_secs(10));
    assert!(
        body.contains(r#""total":41,"successful":41,"failed":0"#),
        "{body}"
    );
    let n = slow.now.lock().expect("lock");
    assert_eq!(
        n.1,
        fanout::FANOUT,
        "the first chunk runs together, never more"
    );
    let asked = slow.asked.lock().expect("lock");
    assert_eq!(asked.len(), 40);
    assert!(asked.iter().all(|t| *t == fanout::PER_NODE), "{asked:?}");
}

// docs/specs/security-parity AC-62
#[test]
fn a_chunk_that_starts_past_the_deadline_is_never_asked() {
    let (certs, slow) = slow(40, Duration::from_millis(300));
    let overall = Duration::from_millis(250);
    let body = certs_gather(&certs, None, CertType::Http, overall);
    assert!(
        body.contains(r#""total":41,"successful":33,"failed":8"#),
        "{body}"
    );
    assert_eq!(body.matches(r#""reason":"timed out""#).count(), 8, "{body}");
    let asked = slow.asked.lock().expect("lock");
    assert_eq!(asked.len(), fanout::FANOUT, "only the first chunk");
    assert!(
        asked.iter().all(|t| *t <= overall && *t > Duration::ZERO),
        "each waits at most what is left: {asked:?}"
    );
}

// docs/specs/security-parity AC-62
#[test]
fn a_listing_reserves_every_answer_before_it_asks() {
    let budget = oss_mem::MemoryBudget::new(
        &oss_mem::BudgetConfig::new(1 << 30)
            .with_pool(oss_mem::Pool::RequestBodies, 4 * MAX_BODY)
            .expect("pool"),
    );
    let (certs, peers) = {
        let (_, p) = rig(vec![("n2", Some(r#"{"http":[]}"#))]);
        let c = Certificates::new("n1", "cluster-a").with_budget(budget);
        c.set_forward(Arc::clone(&p) as Arc<dyn CertSend>);
        (c, p)
    };
    assert!(
        certs
            .gather(None, CertType::Http, Duration::from_secs(1))
            .is_err(),
        "three nodes need six answers' room"
    );
    assert!(
        peers.asked.lock().expect("lock").is_empty(),
        "nothing was asked"
    );
    assert!(
        certs
            .gather(Some("n1,n2"), CertType::Http, Duration::from_secs(1))
            .is_ok()
    );
}

const MAX_BODY: usize = oss_transport::actions::security_certs::MAX_CERTS_BODY;
