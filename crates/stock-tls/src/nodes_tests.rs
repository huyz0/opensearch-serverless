//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: small offsets, lengths and instants in tests.
#![allow(clippy::arithmetic_side_effects, clippy::cast_possible_truncation)]

use super::*;
use oss_transport::secure::Authorize;

fn names(list: &[&str]) -> NodeNames {
    NodeNames::new(&list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn node_names_match_as_the_plugin_matches_them() {
    let p = "CN=node-1.example.com,OU=Ops,O=Example Inc.,DC=example,DC=com";
    assert!(names(&[p]).matches(p));
    assert!(names(&[&p.to_lowercase()]).matches(p), "case is ignored");
    assert!(
        names(&["CN=node-1.example.com,OU=Ops,O=ExampleInc.,DC=example,DC=com"]).matches(p),
        "spaces are dropped too"
    );
    assert!(names(&["CN=node-*.example.com,*"]).matches(p));
    assert!(names(&["cn=node-?.example.com*"]).matches(p));
    assert!(names(&["/cn=node-[0-9]\\.example\\.com,.*/"]).matches(p));
    assert!(names(&["*"]).matches(p));
    assert!(
        !names(&["CN=node-1.example.com"]).matches(p),
        "exact means whole"
    );
    assert!(
        !names(&["/node-1/"]).matches(p),
        "a regex matches the whole principal"
    );
    assert!(!names(&["CN=node-2*"]).matches(p));
    assert!(!names(&[" ", ""]).matches(p), "blank entries match nothing");
    assert!(!names(&["*"]).matches(""), "an empty principal is no node");
    assert!(
        NodeNames::new(&["/(/".to_owned()])
            .unwrap_err()
            .contains("[/(/]")
    );
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn glob_backs_up_as_the_plugin_does() {
    let g = |p: &str, t: &str| {
        glob(
            &p.chars().collect::<Vec<_>>(),
            &t.chars().collect::<Vec<_>>(),
        )
    };
    assert!(g("a*b*c", "axxbyybc"));
    assert!(g("*", ""));
    assert!(g("a**", "a"));
    assert!(!g("a*b", "axxbc"));
    assert!(!g("?", ""));
    assert!(g("*ab", "aab"));
}

fn refused(check: &NodeCheck, headers: &[(&str, &str)]) -> Option<String> {
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    check
        .check("cluster:monitor/health", &headers)
        .err()
        .map(|e| {
            assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(68)));
            assert!(e.complete, "nothing of the refusal is left out");
            e.message.unwrap()
        })
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_peer_that_is_no_node_is_refused_for_every_request() {
    let stranger = NodeCheck {
        principal: Some("CN=client".into()),
        node: false,
    };
    assert_eq!(
        refused(&stranger, &[]).as_deref(),
        Some(
            "Node presenting certificate with SSL Principal {CN=client} could not securely connect \
             to the cluster. Please ensure the principal is correct and present in the nodes_dn list."
        )
    );
    let node = NodeCheck {
        principal: Some("CN=n".into()),
        node: true,
    };
    assert_eq!(
        refused(&node, &[("_opendistro_security_remotecn", "c")]),
        None
    );
    let spoof = refused(
        &node,
        &[("_opendistro_security_ssl_transport_principal", "CN=admin")],
    )
    .unwrap();
    assert!(
        spoof.starts_with("Illegal parameter in http or transport request found.\n"),
        "{spoof}"
    );
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn the_node_oid_is_found_as_the_plugin_finds_it() {
    use rcgen::{CertificateParams, KeyPair, SanType};
    let cert = |oid: &[u64]| {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.subject_alt_names = vec![SanType::DnsName("n".try_into().unwrap())];
        if !oid.is_empty() {
            params
                .custom_extensions
                .push(rcgen::CustomExtension::from_oid_content(
                    &[2, 5, 29, 17],
                    san_with_oid(oid),
                ));
            params.subject_alt_names.clear();
        }
        params
            .self_signed(&KeyPair::generate().unwrap())
            .unwrap()
            .der()
            .to_vec()
    };
    assert!(carries_oid(&cert(&[1, 2, 3, 4, 5, 5]), "1.2.3.4.5.5"));
    assert!(
        carries_oid(&cert(&[1, 2, 3, 4, 5, 55]), "1.2.3.4.5.5"),
        "the plugin's substring match"
    );
    assert!(!carries_oid(&cert(&[1, 2, 3, 4, 5, 6]), "1.2.3.4.5.5"));
    assert!(!carries_oid(&cert(&[]), "1.2.3.4.5.5"));
    assert!(!carries_oid(b"junk", "1.2.3.4.5.5"));
}

/// A SubjectAltName holding one registered ID.
fn san_with_oid(arcs: &[u64]) -> Vec<u8> {
    let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for &a in &arcs[2..] {
        let mut enc = vec![(a & 0x7f) as u8];
        let mut v = a >> 7;
        while v > 0 {
            enc.insert(0, ((v & 0x7f) as u8) | 0x80);
            v >>= 7;
        }
        body.extend(enc);
    }
    let mut id = vec![0x88, body.len() as u8];
    id.extend(body);
    let mut seq = vec![0x30, id.len() as u8];
    seq.extend(id);
    seq
}

// docs/specs/stock-transport-tls AC-3
#[test]
fn a_peer_that_is_no_node_sends_no_internal_or_shard_request() {
    let stranger = NodeCheck {
        principal: Some("CN=client".into()),
        node: false,
    };
    let kind = |action: &str| stranger.check(action, &[]).unwrap_err().kind;
    let security = kind("internal:cluster/coordination/join");
    assert_ne!(security, Some(ExceptionKind::OpenSearch(68)), "internal");
    assert_eq!(
        kind("indices:data/write/bulk[s]"),
        security,
        "a shard action"
    );
    assert_eq!(
        kind("indices:data/read/get"),
        Some(ExceptionKind::OpenSearch(68))
    );
    assert_eq!(
        kind("internal:transport/handshake"),
        Some(ExceptionKind::OpenSearch(68)),
        "the handshake goes on to the principal"
    );
}
