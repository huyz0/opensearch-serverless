//! The domain end to end: a signed response exchanged for a token the domain then accepts, the
//! challenge and the logout URL read back, and the bound on verifications.
#![allow(clippy::disallowed_methods)]

use std::sync::atomic::AtomicU64;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

use super::*;
use crate::security_saml::test_idp::{ACS, BASE, IDP, Idp, NOW, REQUEST, SP};
use crate::security_saml::token::{Expiry, derive_key};

const SLO: &str = "https://idp.example.com/slo";

fn settings(idp: &Idp, slo: Option<&str>) -> SamlSettings {
    SamlSettings {
        metadata: Metadata::Content(
            idp.metadata("https://idp.example.com/sso", slo)
                .into_bytes(),
        ),
        idp_entity_id: IDP.to_owned(),
        sp_entity_id: SP.to_owned(),
        dashboards_url: "https://dash.example.com".to_owned(),
        key: derive_key("dGhlIHNhbWwgZXhjaGFuZ2Uga2V5IG9mIHRoaXMgdGVzdCBpZHA").unwrap(),
        roles_key: Some("roles".to_owned()),
        roles_separator: None,
        subject_key: None,
        expiry: Expiry::default(),
        force_authn: None,
        allow_private: false,
    }
}

fn domain(s: SamlSettings) -> (Arc<Saml>, Arc<AtomicU64>) {
    let at = Arc::new(AtomicU64::new(u64::try_from(NOW).unwrap()));
    let read = Arc::clone(&at);
    let now: WallClock = Arc::new(move || read.load(Ordering::SeqCst));
    let fetch: Fetch = Arc::new(|_| Err("no network".to_owned()));
    (Saml::new(s, fetch, now).unwrap(), at)
}

fn body(xml: &str, request: Option<&str>) -> Vec<u8> {
    let request = request.map_or("null".to_owned(), |r| format!("\"{r}\""));
    format!(
        "{{\"SAMLResponse\":\"{}\",\"RequestId\":{request}}}",
        STANDARD.encode(xml)
    )
    .into_bytes()
}

fn token_of(answer: &str) -> &str {
    answer
        .strip_prefix("{\"authorization\":\"bearer ")
        .and_then(|t| t.strip_suffix("\"}"))
        .unwrap()
}

#[test]
fn a_signed_response_is_exchanged_once_for_a_token_the_domain_accepts() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, Some(SLO)));
    let signed = idp.sign(BASE, "_assert1");
    let answer = saml.exchange(&body(&signed, Some(REQUEST))).unwrap();
    let token = token_of(&answer);
    let vouched = saml.verify(token).unwrap();
    assert_eq!(vouched.subject, "alice@example.com");
    assert_eq!(vouched.roles, vec!["admin".to_owned(), "reader".to_owned()]);
    assert_eq!(
        vouched.attributes,
        vec![
            ("attr.jwt.sub".into(), "alice@example.com".into()),
            ("attr.jwt.saml_nif".into(), "u".into()),
            ("attr.jwt.saml_si".into(), "_sess1".into()),
        ]
    );
    // AUTO expiry takes the session end.
    assert_eq!(claim(token, "exp"), None);
    let payload = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(
        payload.contains(&format!("\"exp\":{}", NOW + 8 * 3600 - 60)),
        "{payload}"
    );
    let again = saml.exchange(&body(&signed, Some(REQUEST))).unwrap_err();
    assert!(
        matches!(&again, Refused::Unauthorized(w) if w.contains("already exchanged")),
        "{again:?}"
    );
    assert!(saml.verify(&format!("{token}x")).is_none());
    assert!(saml.live().current().is_some());
}

#[test]
fn the_subject_and_roles_follow_the_configured_attributes() {
    let idp = Idp::new();
    let mut s = settings(&idp, None);
    s.subject_key = Some("uid".to_owned());
    s.roles_separator = Some(regex::Regex::new(",\\s*").unwrap());
    let (saml, _) = domain(s);
    let xml = BASE.replacen(
        "<saml:AttributeValue xsi:type=\"xs:string\">admin</saml:AttributeValue>",
        "<saml:AttributeValue xsi:type=\"xs:string\">admin, ops,</saml:AttributeValue>",
        1,
    )
    .replacen("</saml:AttributeStatement>", "<saml:Attribute Name=\"uid\"><saml:AttributeValue>al</saml:AttributeValue></saml:Attribute></saml:AttributeStatement>", 1);
    let answer = saml
        .exchange(&body(&idp.sign(&xml, "_assert1"), Some(REQUEST)))
        .unwrap();
    let vouched = saml.verify(token_of(&answer)).unwrap();
    assert_eq!(vouched.subject, "al");
    assert_eq!(vouched.roles, vec!["admin", "ops", "reader"]);
    assert!(
        vouched
            .attributes
            .contains(&("attr.jwt.saml_ni".into(), "alice@example.com".into()))
    );
    // Without the subject attribute there is no subject.
    let missing = idp.sign(&BASE.replacen("_assert1", "_assert2", 2), "_assert2");
    let err = saml.exchange(&body(&missing, Some(REQUEST))).unwrap_err();
    assert!(
        matches!(&err, Refused::Unauthorized(w) if w.contains("no subject")),
        "{err:?}"
    );
}

#[test]
fn without_a_roles_key_the_token_carries_no_roles() {
    let idp = Idp::new();
    let mut s = settings(&idp, None);
    s.roles_key = None;
    s.expiry = Expiry::parse("now + 1").unwrap();
    let (saml, _) = domain(s);
    let answer = saml
        .exchange(&body(&idp.sign(BASE, "_assert1"), Some(REQUEST)))
        .unwrap();
    let token = token_of(&answer);
    let payload = String::from_utf8(
        URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(!payload.contains("roles"), "{payload}");
    assert!(
        payload.contains(&format!("\"exp\":{}", NOW + 60)),
        "{payload}"
    );
    assert!(saml.verify(token).unwrap().roles.is_empty());
}

#[test]
fn a_bad_exchange_is_refused_and_never_locks_out_a_good_one() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, None));
    let wrong = Idp::new().sign(BASE, "_assert1");
    let err = saml.exchange(&body(&wrong, Some(REQUEST))).unwrap_err();
    assert!(matches!(err, Refused::Unauthorized(_)));
    assert_eq!(
        saml.exchange(b"{}"),
        Err(Refused::BadRequest("SAMLResponse is missing from request"))
    );
    assert_eq!(
        saml.exchange(b"x"),
        Err(Refused::BadRequest("JSON could not be parsed"))
    );
    let posted_acs = format!(
        "{{\"SAMLResponse\":\"{}\",\"RequestId\":\"{REQUEST}\",\"acsEndpoint\":\"https://evil/saml/acs\"}}",
        STANDARD.encode(idp.sign(BASE, "_assert1"))
    );
    assert!(
        matches!(saml.exchange(posted_acs.as_bytes()).unwrap_err(), Refused::Unauthorized(w) if w.contains("acsEndpoint"))
    );
    // A flood of junk is refused one by one and never counted against the next login.
    for _ in 0..1_000 {
        assert!(matches!(
            saml.exchange(br#"{"SAMLResponse":"!!"}"#),
            Err(Refused::Unauthorized(_))
        ));
    }
    let good = body(&idp.sign(BASE, "_assert1"), Some(REQUEST));
    assert!(saml.exchange(&good).is_ok());
}

#[test]
fn verifications_in_flight_are_bounded() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, None));
    saml.busy.store(MAX_BUSY, Ordering::SeqCst);
    assert_eq!(saml.exchange(b"{}"), Err(Refused::Throttled));
    assert_eq!(saml.busy.load(Ordering::SeqCst), MAX_BUSY);
    // One under the bound is served, and released after.
    saml.busy.store(MAX_BUSY - 1, Ordering::SeqCst);
    assert!(matches!(saml.exchange(b"{}"), Err(Refused::BadRequest(_))));
    assert_eq!(saml.busy.load(Ordering::SeqCst), MAX_BUSY - 1);
    saml.busy.store(0, Ordering::SeqCst);
    assert!(matches!(saml.exchange(b"{}"), Err(Refused::BadRequest(_))));
    assert_eq!(
        saml.busy.load(Ordering::SeqCst),
        0,
        "released after a refusal"
    );
}

#[test]
fn the_challenge_sends_an_authn_request_and_forces_authn_without_logout() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, None));
    let header = saml.challenge().unwrap();
    assert!(header.starts_with("X-Security-IdP realm=\"OpenSearch Security\" location=\"https://idp.example.com/sso?SAMLRequest="), "{header}");
    let id = header
        .split("requestId=\"")
        .nth(1)
        .unwrap()
        .trim_end_matches('"');
    assert!(id.starts_with("ONELOGIN_"));
    assert_ne!(
        saml.challenge().unwrap(),
        header,
        "each challenge has its own id"
    );
    let xml = inflate(&header);
    assert!(xml.contains("ForceAuthn=\"true\""));
    assert!(xml.contains(&format!("AssertionConsumerServiceURL=\"{ACS}\"")));
    assert!(xml.contains(&format!("ID=\"{id}\"")));
    let (with_slo, _) = domain(settings(&idp, Some(SLO)));
    assert!(!inflate(&with_slo.challenge().unwrap()).contains("ForceAuthn"));
    let mut forced = settings(&idp, Some(SLO));
    forced.force_authn = Some(true);
    assert!(inflate(&domain(forced).0.challenge().unwrap()).contains("ForceAuthn=\"true\""));
}

fn inflate(url: &str) -> String {
    use std::io::Read as _;
    let value = url
        .split("SAMLRequest=")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let value = value
        .replace("%2B", "+")
        .replace("%2F", "/")
        .replace("%3D", "=");
    let raw = STANDARD.decode(value).unwrap();
    let mut out = String::new();
    flate2::read::DeflateDecoder::new(&raw[..])
        .read_to_string(&mut out)
        .unwrap();
    out
}

#[test]
fn a_logout_url_names_the_user_when_the_idp_has_one() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, Some(SLO)));
    let attrs = |name: &str| match name {
        "attr.jwt.sub" => Some("alice".to_owned()),
        "attr.jwt.saml_nif" => Some("email".to_owned()),
        "attr.jwt.saml_si" => Some("_s1".to_owned()),
        _ => None,
    };
    let url = saml.logout_url(&attrs).unwrap();
    assert!(url.starts_with(&format!("{SLO}?SAMLRequest=")));
    let xml = inflate(&url);
    assert!(
        xml.contains(
            "Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\">alice</saml:NameID>"
        ),
        "{xml}"
    );
    assert!(xml.contains("<samlp:SessionIndex>_s1</samlp:SessionIndex>"));
    assert_eq!(saml.logout_url(&|_| None), None, "not a SAML user");
    let (no_slo, _) = domain(settings(&idp, None));
    assert_eq!(no_slo.logout_url(&attrs), None);
    let mut by_attr = settings(&idp, Some(SLO));
    by_attr.subject_key = Some("uid".to_owned());
    assert_eq!(domain(by_attr).0.logout_url(&attrs), None, "needs saml_ni");
}

#[test]
fn metadata_from_a_url_is_absent_until_fetched() {
    let idp = Idp::new();
    let mut s = settings(&idp, None);
    s.metadata = Metadata::Url("https://idp.example.com/md".to_owned());
    let (saml, _) = domain(s);
    assert_eq!(saml.challenge(), None);
    let err = saml
        .exchange(&body(&idp.sign(BASE, "_assert1"), Some(REQUEST)))
        .unwrap_err();
    assert!(
        matches!(&err, Refused::Unauthorized(w) if w.contains("not held")),
        "{err:?}"
    );
    let mut bad = settings(&idp, None);
    bad.metadata = Metadata::Content(b"<x/>".to_vec());
    assert!(Saml::new(bad, Arc::new(|_| Err(String::new())), Arc::new(|| 0)).is_err());
}

#[test]
fn the_request_path_never_fetches_metadata() {
    let idp = Idp::new();
    let mut s = settings(&idp, Some(SLO));
    s.metadata = Metadata::Url("https://idp.example.com/md".to_owned());
    let calls = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&calls);
    let md = idp.metadata("https://idp.example.com/sso", Some(SLO));
    let fetch: Fetch = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(md.clone().into_bytes())
    });
    let at = u64::try_from(NOW).unwrap();
    let saml = Saml::new(s, fetch, Arc::new(move || at)).unwrap();
    let good = body(&idp.sign(BASE, "_assert1"), Some(REQUEST));
    assert!(saml.exchange(&good).is_err(), "not held before a fetch");
    assert_eq!(saml.challenge(), None);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    saml.live().refresh().unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "only the background refresh fetches"
    );
    let answer = saml.exchange(&good).unwrap();
    assert!(saml.verify(token_of(&answer)).is_some());
    assert!(saml.challenge().is_some());
    let _ = saml.logout_url(&|_| None);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the request path made no call"
    );
}

// docs/specs/security-parity AC-59
#[test]
fn a_token_lives_only_as_long_as_its_idp() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, None));
    let answer = saml
        .exchange(&body(&idp.sign(BASE, "_assert1"), Some(REQUEST)))
        .unwrap();
    let token = token_of(&answer);
    let (same, _) = domain(settings(&idp, None));
    assert_eq!(same.idp(), saml.idp());
    assert!(
        same.verify(token).is_some(),
        "another node with the same settings"
    );
    let mut roles = settings(&idp, None);
    roles.roles_key = Some("groups".to_owned());
    assert!(domain(roles).0.verify(token).is_some(), "not an IdP change");
    let mut other = settings(&idp, None);
    other.idp_entity_id = "http://other-idp".to_owned();
    other.metadata = Metadata::Content(
        idp.metadata("https://idp.example.com/sso", None)
            .replace(IDP, "http://other-idp")
            .into_bytes(),
    );
    let (moved, _) = domain(other);
    assert_ne!(moved.idp(), saml.idp());
    assert!(moved.verify(token).is_none(), "another IdP refuses it");
    let mut url = settings(&idp, None);
    url.metadata = Metadata::Url("https://idp.example.com/md".to_owned());
    assert!(
        domain(url).0.verify(token).is_none(),
        "another metadata source"
    );
}

// docs/specs/security-parity AC-56
#[test]
fn a_rebuilt_domain_keeps_the_assertions_already_taken() {
    let idp = Idp::new();
    let (saml, _) = domain(settings(&idp, None));
    let signed = body(&idp.sign(BASE, "_assert1"), Some(REQUEST));
    assert!(saml.exchange(&signed).is_ok());
    let now: WallClock = Arc::new(|| u64::try_from(NOW).unwrap());
    let fetch: Fetch = Arc::new(|_| Err("no network".to_owned()));
    let rebuilt = Saml::after(
        settings(&idp, None),
        fetch.clone(),
        Arc::clone(&now),
        Some(&saml),
    )
    .unwrap();
    assert!(
        rebuilt.exchange(&signed).is_err(),
        "replayed after a rebuild"
    );
    let fresh = Saml::new(settings(&idp, None), fetch, now).unwrap();
    assert!(
        fresh.exchange(&signed).is_ok(),
        "a new domain alone does not know it"
    );
}
