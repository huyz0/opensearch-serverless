//! A SAML response checked as stock's strict java-saml checks it (docs/adr/0146): the cheap
//! structure, issuer and time checks first, the signature last, and the claims read from the
//! verified tree itself.

use oss_xmldsig::{DSIG_NS, Document, Limits, PublicKey, verify_enveloped};

/// The SAML protocol namespace.
pub const SAMLP: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
/// The SAML assertion namespace.
pub const SAML: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
/// java-saml's allowed clock drift, seconds.
pub const DRIFT: i64 = 180;
/// The most decoded response bytes.
pub const MAX_RESPONSE: usize = 512 * 1024;

const SUCCESS: &str = "urn:oasis:names:tc:SAML:2.0:status:Success";

/// What the response must match.
#[derive(Debug, Clone, Copy)]
pub struct Expect<'a> {
    /// The IdP's entity id: every `Issuer`.
    pub idp: &'a str,
    /// The SP's entity id: an `Audience`, when any is given.
    pub sp: &'a str,
    /// The ACS URL: `Destination` and the bearer `Recipient`.
    pub acs: &'a str,
    /// The AuthnRequest's id, when the caller gives one.
    pub request_id: Option<&'a str>,
    /// Now, seconds since the epoch.
    pub now: i64,
}

/// What a valid response says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// The assertion's `ID`, for the replay set.
    pub assertion_id: String,
    /// When the assertion stops being usable, for the replay set.
    pub usable_until: i64,
    /// The `NameID`.
    pub name_id: Option<String>,
    /// The `NameID` format URI.
    pub name_id_format: Option<String>,
    /// The `AuthnStatement` `SessionIndex`.
    pub session_index: Option<String>,
    /// The `AuthnStatement` `SessionNotOnOrAfter`.
    pub session_end: Option<i64>,
    /// Each attribute's name and values, in document order.
    pub attributes: Vec<(String, Vec<String>)>,
}

impl Login {
    /// The values of attribute `name`.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&[String]> {
        self.attributes
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_slice())
    }
}

/// Checks `xml` against `keys` and `expect`.
///
/// # Errors
///
/// Why the response is refused, for the log; the caller answers 401 whatever it is.
pub fn check(xml: &[u8], keys: &[PublicKey], expect: &Expect<'_>) -> Result<Login, String> {
    let limits = Limits {
        max_bytes: MAX_RESPONSE,
        ..Limits::default()
    };
    let doc = Document::parse(xml, limits).map_err(|e| e.to_string())?;
    let response = 0;
    if !doc.is(response, SAMLP, "Response") {
        return Err("the root is not a samlp:Response".to_owned());
    }
    if doc.attr(response, "Version") != Some("2.0") {
        return Err("the response is not SAML 2.0".to_owned());
    }
    status(&doc, response)?;
    if let Some(issuer) = child(&doc, response, SAML, "Issuer") {
        same_issuer(&doc, issuer, expect.idp)?;
    }
    let answers = doc.attr(response, "InResponseTo");
    in_response_to(answers, expect.request_id)?;
    // java-saml compares the response's with a named request id even when it is absent.
    if let (None, Some(r)) = (answers, expect.request_id) {
        return Err(format!(
            "the response answers no request, and the caller named [{r}]"
        ));
    }
    if let Some(destination) = doc.attr(response, "Destination")
        && destination != expect.acs
    {
        return Err(format!(
            "the Destination [{destination}] is not the ACS URL"
        ));
    }
    let assertion = only_assertion(&doc)?;
    let issuer = child(&doc, assertion, SAML, "Issuer")
        .ok_or_else(|| "the assertion has no Issuer".to_owned())?;
    same_issuer(&doc, issuer, expect.idp)?;
    let usable_until = super::conditions::check(&doc, assertion, expect)?;
    let session = super::conditions::session(&doc, assertion, expect.now)?;
    signed(&doc, response, assertion, keys)?;
    let subject = child(&doc, assertion, SAML, "Subject");
    let name_id = subject.and_then(|s| child(&doc, s, SAML, "NameID"));
    Ok(Login {
        assertion_id: doc
            .attr(assertion, "ID")
            .ok_or_else(|| "the assertion has no ID".to_owned())?
            .to_owned(),
        usable_until,
        name_id: name_id.and_then(|n| doc.text(n)),
        name_id_format: name_id
            .and_then(|n| doc.attr(n, "Format"))
            .map(str::to_owned),
        session_index: session.index,
        session_end: session.end,
        attributes: attributes(&doc, assertion)?,
    })
}

/// The first child element of `id` named `local` in `ns`.
pub(super) fn child(doc: &Document, id: usize, ns: &str, local: &str) -> Option<usize> {
    doc.child_elements(id).find(|c| doc.is(*c, ns, local))
}

/// Every child element of `id` named `local` in `ns`.
pub(super) fn children<'d>(
    doc: &'d Document,
    id: usize,
    ns: &'d str,
    local: &'d str,
) -> impl Iterator<Item = usize> + 'd {
    doc.child_elements(id)
        .filter(move |c| doc.is(*c, ns, local))
}

fn status(doc: &Document, response: usize) -> Result<(), String> {
    let code = child(doc, response, SAMLP, "Status")
        .and_then(|s| child(doc, s, SAMLP, "StatusCode"))
        .and_then(|c| doc.attr(c, "Value"));
    match code {
        Some(SUCCESS) => Ok(()),
        Some(other) => Err(format!("the status is [{other}]")),
        None => Err("the response has no StatusCode".to_owned()),
    }
}

fn same_issuer(doc: &Document, issuer: usize, idp: &str) -> Result<(), String> {
    match doc.text(issuer) {
        Some(text) if text.trim() == idp => Ok(()),
        other => Err(format!(
            "the Issuer [{}] is not the IdP",
            other.unwrap_or_default()
        )),
    }
}

/// An `InResponseTo` against the caller's request id: equal when both are given, and refused
/// when only the document names one (stock refuses an unsolicited reply to a request).
pub(super) fn in_response_to(found: Option<&str>, request_id: Option<&str>) -> Result<(), String> {
    match (found, request_id) {
        (Some(f), Some(r)) if f != r => Err(format!(
            "the InResponseTo [{f}] is not the request id [{r}]"
        )),

        (Some(f), None) => Err(format!(
            "the InResponseTo [{f}] answers a request the caller did not name"
        )),
        _ => Ok(()),
    }
}

/// The one assertion in the document, a child of the response; encrypted ones are refused.
fn only_assertion(doc: &Document) -> Result<usize, String> {
    let mut found = None;
    for e in doc.elements() {
        if doc.is(e, SAML, "EncryptedAssertion") || doc.is(e, SAML, "EncryptedAttribute") {
            return Err("an encrypted assertion or attribute (not supported)".to_owned());
        }
        if doc.is(e, SAML, "Assertion") {
            if found.is_some() {
                return Err("more than one assertion".to_owned());
            }
            found = Some(e);
        }
    }
    let assertion = found.ok_or_else(|| "the response has no assertion".to_owned())?;
    if doc.node(assertion).parent != Some(0) {
        return Err("the assertion is not a child of the response".to_owned());
    }
    Ok(assertion)
}

/// Each signature must be a direct child of the response or the assertion and must verify, and
/// the assertion must be signed itself or sit in the signed response.
fn signed(
    doc: &Document,
    response: usize,
    assertion: usize,
    keys: &[PublicKey],
) -> Result<(), String> {
    let mut covered = false;
    for sig in doc.elements().filter(|e| doc.is(*e, DSIG_NS, "Signature")) {
        let parent = doc.node(sig).parent;
        if parent != Some(response) && parent != Some(assertion) {
            return Err("a signature outside the response and the assertion".to_owned());
        }
        let element = verify_enveloped(doc, sig, keys).map_err(|e| e.to_string())?;
        covered |= element == assertion || element == response;
    }
    if covered {
        Ok(())
    } else {
        Err("neither the response nor the assertion is signed".to_owned())
    }
}

fn attributes(doc: &Document, assertion: usize) -> Result<Vec<(String, Vec<String>)>, String> {
    // ALLOC: the assertion's attributes, bounded by the parser's node limit.
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for statement in children(doc, assertion, SAML, "AttributeStatement") {
        for attribute in children(doc, statement, SAML, "Attribute") {
            let name = doc
                .attr(attribute, "Name")
                .ok_or_else(|| "an attribute without a Name".to_owned())?;
            if out.iter().any(|(n, _)| n == name) {
                return Err(format!("the attribute [{name}] appears twice"));
            }
            let values = children(doc, attribute, SAML, "AttributeValue")
                .filter_map(|v| doc.text(v))
                .collect();
            out.push((name.to_owned(), values));
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "response_tests.rs"]
mod tests;
