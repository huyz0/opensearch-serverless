//! A test IdP: an ECDSA P-256 key and certificate made at test time, and responses signed with
//! the verifier's own exclusive canonicalisation (pinned to the JDK by oss-xmldsig's fixtures).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_xmldsig::{DSIG_NS, Document, Limits, PublicKey, exclusive};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};

/// The IdP entity id the base response names.
pub const IDP: &str = "http://idp.example.com/metadata";
/// The SP entity id its audience names.
pub const SP: &str = "https://dash.example.com";
/// The ACS URL its destination and recipient name.
pub const ACS: &str = "https://dash.example.com/_opendistro/_security/saml/acs";
/// The request id it answers.
pub const REQUEST: &str = "ONELOGIN_req1";
/// 2026-12-07T10:01:00Z, inside every window of the base response.
pub const NOW: i64 = 1_796_637_660;

/// The unsigned base response: assertion `_assert1` inside response `_resp1`.
pub const BASE: &str = r#"<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp1" Version="2.0" IssueInstant="2026-12-07T10:00:00Z" Destination="https://dash.example.com/_opendistro/_security/saml/acs" InResponseTo="ONELOGIN_req1"><saml:Issuer>http://idp.example.com/metadata</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status><saml:Assertion xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" ID="_assert1" Version="2.0" IssueInstant="2026-12-07T10:00:00Z"><saml:Issuer>http://idp.example.com/metadata</saml:Issuer><saml:Subject><saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified">alice@example.com</saml:NameID><saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData InResponseTo="ONELOGIN_req1" NotOnOrAfter="2026-12-07T10:05:00Z" Recipient="https://dash.example.com/_opendistro/_security/saml/acs"/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore="2026-12-07T09:55:00Z" NotOnOrAfter="2026-12-07T10:05:00Z"><saml:AudienceRestriction><saml:Audience>https://dash.example.com</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AuthnStatement AuthnInstant="2026-12-07T10:00:00Z" SessionIndex="_sess1" SessionNotOnOrAfter="2026-12-07T18:00:00Z"><saml:AuthnContext><saml:AuthnContextClassRef>urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport</saml:AuthnContextClassRef></saml:AuthnContext></saml:AuthnStatement><saml:AttributeStatement><saml:Attribute Name="roles" NameFormat="urn:oasis:names:tc:SAML:2.0:attrname-format:basic"><saml:AttributeValue xsi:type="xs:string">admin</saml:AttributeValue><saml:AttributeValue xsi:type="xs:string">reader</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion></samlp:Response>"#;

/// A signing key and its certificate.
pub struct Idp {
    key: EcdsaKeyPair,
    /// The certificate, DER.
    pub cert: Vec<u8>,
}

impl Idp {
    /// A fresh key and self-signed certificate.
    ///
    /// # Panics
    ///
    /// Key generation fails.
    #[must_use]
    pub fn new() -> Self {
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["idp.example.com".to_owned()])
            .unwrap()
            .self_signed(&pair)
            .unwrap();
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            &pair.serialize_der(),
            &SystemRandom::new(),
        )
        .unwrap();
        Self {
            key,
            cert: cert.der().to_vec(),
        }
    }

    /// The certificate as a verifier key.
    ///
    /// # Panics
    ///
    /// The certificate does not parse.
    #[must_use]
    pub fn public(&self) -> PublicKey {
        PublicKey::from_certificate(&self.cert).unwrap()
    }

    /// `xml` with an enveloped signature over the element whose `ID` is `id`, placed after that
    /// element's `Issuer`.
    ///
    /// # Panics
    ///
    /// `xml` has no such element or does not parse.
    #[must_use]
    pub fn sign(&self, xml: &str, id: &str) -> String {
        let digest = {
            let doc = Document::parse(xml.as_bytes(), Limits::default()).unwrap();
            let target = doc
                .elements()
                .find(|e| doc.attr(*e, "ID") == Some(id))
                .unwrap();
            let mut out = Vec::new();
            exclusive(&doc, target, None, &[], &mut out).unwrap();
            STANDARD.encode(ring::digest::digest(&ring::digest::SHA256, &out))
        };
        let signature = format!(
            "<ds:Signature xmlns:ds=\"{DSIG_NS}\"><ds:SignedInfo><ds:CanonicalizationMethod Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/><ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256\"/><ds:Reference URI=\"#{id}\"><ds:Transforms><ds:Transform Algorithm=\"http://www.w3.org/2000/09/xmldsig#enveloped-signature\"/><ds:Transform Algorithm=\"http://www.w3.org/2001/10/xml-exc-c14n#\"/></ds:Transforms><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/><ds:DigestValue>{digest}</ds:DigestValue></ds:Reference></ds:SignedInfo><ds:SignatureValue>SIG</ds:SignatureValue></ds:Signature>"
        );
        let at = xml.find(&format!("ID=\"{id}\"")).unwrap();
        let close = xml[at..]
            .find("</saml:Issuer>")
            .and_then(|i| at.checked_add(i))
            .and_then(|i| i.checked_add("</saml:Issuer>".len()))
            .unwrap();
        let placed = format!("{}{signature}{}", &xml[..close], &xml[close..]);
        let info = {
            let doc = Document::parse(placed.as_bytes(), Limits::default()).unwrap();
            let si = doc
                .elements()
                .find(|e| doc.is(*e, DSIG_NS, "SignedInfo"))
                .unwrap();
            let mut out = Vec::new();
            exclusive(&doc, si, None, &[], &mut out).unwrap();
            out
        };
        let sig = self.key.sign(&SystemRandom::new(), &info).unwrap();
        placed.replacen(">SIG<", &format!(">{}<", STANDARD.encode(sig.as_ref())), 1)
    }

    /// Metadata naming this IdP as [`IDP`], with `sso` and, when given, `slo`.
    #[must_use]
    pub fn metadata(&self, sso: &str, slo: Option<&str>) -> String {
        let cert = STANDARD.encode(&self.cert);
        let redirect = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
        let slo = slo.map_or_else(String::new, |u| {
            format!("<md:SingleLogoutService Binding=\"{redirect}\" Location=\"{u}\"/>")
        });
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- test IdP -->\n<md:EntityDescriptor xmlns:md=\"urn:oasis:names:tc:SAML:2.0:metadata\" xmlns:ds=\"{DSIG_NS}\" entityID=\"{IDP}\"><md:IDPSSODescriptor protocolSupportEnumeration=\"urn:oasis:names:tc:SAML:2.0:protocol\"><md:KeyDescriptor use=\"signing\"><ds:KeyInfo><ds:X509Data><ds:X509Certificate>\n{cert}\n</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>{slo}<md:SingleSignOnService Binding=\"urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST\" Location=\"https://idp.example.com/post\"/><md:SingleSignOnService Binding=\"{redirect}\" Location=\"{sso}\"/></md:IDPSSODescriptor></md:EntityDescriptor>"
        )
    }
}
