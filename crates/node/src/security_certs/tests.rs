//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Mutex;

use oss_format::NodeLease;

use super::*;
use crate::forward::ForwardError;
use std::time::Duration;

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
    assert_eq!(
        certs.local_body(CertType::Transport),
        r#"{"transport":[]}"#
    );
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

fn rig(answers: Vec<(&'static str, Option<&'static str>)>) -> (Certificates, Arc<Peers>) {
    let mut leases: Vec<NodeLease> = ["n1", "n2", "n3", "n4"]
        .iter()
        .map(|id| NodeLease::new(id, "e", "127.0.0.1:1", i64::MAX))
        .collect();
    leases[1].name = Some("second".to_owned());
    leases[3].revoked = true;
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
    let body = certs.gather(None, CertType::Http, Duration::from_secs(10));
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
            assert!(*t <= PER_NODE_FOR_TESTS, "one peer waits at most the per-node bound");
            id.clone()
        })
        .collect();
    asked.sort();
    assert_eq!(asked, ["n2", "n3"], "never itself, never a revoked lease");
}

const PER_NODE_FOR_TESTS: Duration = Duration::from_secs(3);

// docs/specs/security-parity AC-62
#[test]
fn a_selection_by_local_id_or_name_asks_only_those_nodes() {
    let (certs, peers) = rig(vec![("n2", Some(r#"{"http":[]}"#))]);
    let local = certs.gather(Some("_local"), CertType::Http, Duration::from_secs(10));
    assert!(local.starts_with(r#"{"_nodes":{"total":1,"successful":1,"failed":0},"#));
    assert!(peers.asked.lock().expect("lock").is_empty(), "_local sends nothing");
    let own = certs.gather(Some("n1"), CertType::Http, Duration::from_secs(10));
    assert_eq!(own, local, "the node's own id sends nothing either");
    assert!(peers.asked.lock().expect("lock").is_empty());
    let named = certs.gather(Some("second, nX"), CertType::Http, Duration::from_secs(10));
    assert!(
        named.starts_with(r#"{"_nodes":{"total":1,"successful":1,"failed":0},"#),
        "{named}"
    );
    assert!(named.contains(r#""n2":{"name":"second""#));
    let all = certs.gather(Some("_all"), CertType::Http, Duration::from_secs(10));
    assert!(all.contains(r#""total":3"#), "{all}");
    let star = certs.gather(Some("*"), CertType::Http, Duration::from_secs(10));
    assert!(star.contains(r#""total":3"#), "{star}");
    let none = certs.gather(Some("n4"), CertType::Http, Duration::from_secs(10));
    assert!(none.starts_with(r#"{"_nodes":{"total":0,"successful":0,"failed":0},"#), "{none}");
}

// docs/specs/security-parity AC-62
#[test]
fn past_the_overall_deadline_a_peer_is_not_asked_and_counts_as_failed() {
    let (certs, peers) = rig(vec![("n2", Some(r#"{"http":[]}"#))]);
    let body = certs.gather(None, CertType::Http, Duration::ZERO);
    assert!(body.contains(r#""total":3,"successful":1,"failed":2"#), "{body}");
    assert!(body.contains(r#""reason":"timed out""#), "{body}");
    assert!(body.contains(r#""n1":{"name":"n1""#), "this node still answers");
    assert!(peers.asked.lock().expect("lock").is_empty());
}

// docs/specs/security-parity AC-62
#[test]
fn without_a_forwarder_only_this_node_is_listed() {
    let certs = Certificates::new("n1", "c");
    assert_eq!(
        certs.gather(None, CertType::Transport, Duration::from_secs(1)),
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
    assert_eq!(read_peer(&wire(r#"{"http":[]}"#)).as_deref(), Some(r#"{"http":[]}"#));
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
