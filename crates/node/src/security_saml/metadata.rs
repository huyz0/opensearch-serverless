//! The IdP's metadata: its SSO and SLO URLs and its signing keys, read from an
//! `EntityDescriptor` (or one inside an `EntitiesDescriptor`) chosen by entity id.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_xmldsig::{DSIG_NS, Document, Limits, PublicKey};

use super::response::{child, children};

/// The SAML metadata namespace.
pub const MD: &str = "urn:oasis:names:tc:SAML:2.0:metadata";
/// The HTTP-Redirect binding.
pub const REDIRECT: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect";
/// The most metadata bytes.
pub const MAX_METADATA: usize = 1024 * 1024;
/// The most signing keys kept.
pub const MAX_KEYS: usize = 16;

/// What the node needs from the IdP's metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Idp {
    /// The HTTP-Redirect single sign-on URL.
    pub sso: String,
    /// The HTTP-Redirect single logout URL, when there is one.
    pub slo: Option<String>,
    /// The signing keys, any of which may sign a response.
    pub keys: Vec<PublicKey>,
}

/// The parser's bounds for metadata: an aggregate may be large, and comments are dropped
/// because no signature covers the document here.
fn limits() -> Limits {
    Limits {
        max_bytes: MAX_METADATA,
        max_depth: 64,
        max_nodes: 65_536,
        comments: true,
    }
}

/// Reads the IdP `entity_id` out of `xml`.
///
/// # Errors
///
/// The document does not parse, does not describe `entity_id` as an IdP, or names no
/// redirect SSO URL or no usable signing certificate.
pub fn parse(xml: &[u8], entity_id: &str) -> Result<Idp, String> {
    let doc = Document::parse(xml, limits()).map_err(|e| format!("the metadata: {e}"))?;
    let entity = doc
        .elements()
        .find(|e| doc.is(*e, MD, "EntityDescriptor") && doc.attr(*e, "entityID") == Some(entity_id))
        .ok_or_else(|| format!("the metadata does not describe [{entity_id}]"))?;
    let sso_descriptor = child(&doc, entity, MD, "IDPSSODescriptor")
        .ok_or_else(|| format!("[{entity_id}] is not an identity provider"))?;
    let sso = service(&doc, sso_descriptor, "SingleSignOnService")
        .ok_or_else(|| "the metadata names no HTTP-Redirect SingleSignOnService".to_owned())?;
    let slo = service(&doc, sso_descriptor, "SingleLogoutService");
    // ALLOC: at most MAX_KEYS keys.
    let mut keys = Vec::new();
    for descriptor in children(&doc, sso_descriptor, MD, "KeyDescriptor") {
        if !matches!(doc.attr(descriptor, "use"), None | Some("signing")) {
            continue;
        }
        let certs = child(&doc, descriptor, DSIG_NS, "KeyInfo")
            .and_then(|k| child(&doc, k, DSIG_NS, "X509Data"))
            .into_iter()
            .flat_map(|d| children(&doc, d, DSIG_NS, "X509Certificate"));
        for cert in certs {
            let Some(der) = doc.text(cert).and_then(|t| decode(&t)) else {
                continue;
            };
            // A key this verifier cannot use (Ed25519, small RSA) is skipped, not fatal.
            if let Ok(key) = PublicKey::from_certificate(&der)
                && keys.len() < MAX_KEYS
                && !keys.contains(&key)
            {
                keys.push(key);
            }
        }
    }
    if keys.is_empty() {
        return Err("the metadata names no usable signing certificate".to_owned());
    }
    Ok(Idp { sso, slo, keys })
}

fn service(doc: &Document, descriptor: usize, local: &str) -> Option<String> {
    children(doc, descriptor, MD, local)
        .find(|s| doc.attr(*s, "Binding") == Some(REDIRECT))
        .and_then(|s| doc.attr(s, "Location"))
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
}

fn decode(text: &str) -> Option<Vec<u8>> {
    // ALLOC: one certificate's text, bounded by the metadata.
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD.decode(compact).ok()
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;
