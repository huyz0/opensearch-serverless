//! What the node sends the IdP through the browser, as stock builds it with java-saml: the
//! `AuthnRequest` of the 401 challenge and the `LogoutRequest` of `sso_logout_url`, both
//! deflated, base64 and URL-encoded for the HTTP-Redirect binding, unsigned.

use std::io::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::rand::{SecureRandom, SystemRandom};

use super::response::{SAML, SAMLP};

/// The name-id format the AuthnRequest asks for (java-saml's default).
pub const UNSPECIFIED: &str = "urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified";
const POST: &str = "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST";

/// The SP side of a request.
#[derive(Debug, Clone, Copy)]
pub struct Sp<'a> {
    /// The SP entity id, the `Issuer`.
    pub entity_id: &'a str,
    /// The ACS URL the IdP posts to.
    pub acs: &'a str,
}

/// A fresh request id: `ONELOGIN_` and 128 random bits in hex, so it never starts with a digit.
///
/// # Errors
///
/// The system's random source failed.
pub fn new_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "no random bytes for a SAML request id".to_owned())?;
    // ALLOC: one 41-byte id.
    let mut id = String::from("ONELOGIN_");
    for b in bytes {
        id.push_str(&format!("{b:02x}"));
    }
    Ok(id)
}

/// `seconds` as an `xs:dateTime` in UTC.
#[must_use]
pub fn instant(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .strftime("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// The `AuthnRequest` XML for `sso`.
#[must_use]
pub fn authn_request(sp: &Sp<'_>, sso: &str, id: &str, now: i64, force_authn: bool) -> String {
    let force = if force_authn {
        " ForceAuthn=\"true\""
    } else {
        ""
    };
    format!(
        "<samlp:AuthnRequest xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"{}\" Version=\"2.0\" IssueInstant=\"{}\"{force} ProtocolBinding=\"{POST}\" AssertionConsumerServiceURL=\"{}\" Destination=\"{}\"><saml:Issuer>{}</saml:Issuer><samlp:NameIDPolicy Format=\"{UNSPECIFIED}\" AllowCreate=\"true\"/></samlp:AuthnRequest>",
        escape(id),
        instant(now),
        escape(sp.acs),
        escape(sso),
        escape(sp.entity_id),
    )
}

/// What a logout names.
#[derive(Debug, Clone, Copy)]
pub struct Logout<'a> {
    /// The `NameID`.
    pub name_id: &'a str,
    /// The `NameID` format URI.
    pub format: Option<&'a str>,
    /// The session index.
    pub session_index: Option<&'a str>,
}

/// The `LogoutRequest` XML for `slo`.
#[must_use]
pub fn logout_request(sp: &Sp<'_>, slo: &str, id: &str, now: i64, who: &Logout<'_>) -> String {
    let format = who
        .format
        .map_or_else(String::new, |f| format!(" Format=\"{}\"", escape(f)));
    let session = who.session_index.map_or_else(String::new, |s| {
        format!("<samlp:SessionIndex>{}</samlp:SessionIndex>", escape(s))
    });
    format!(
        "<samlp:LogoutRequest xmlns:samlp=\"{SAMLP}\" xmlns:saml=\"{SAML}\" ID=\"{}\" Version=\"2.0\" IssueInstant=\"{}\" Destination=\"{}\"><saml:Issuer>{}</saml:Issuer><saml:NameID{format}>{}</saml:NameID>{session}</samlp:LogoutRequest>",
        escape(id),
        instant(now),
        escape(slo),
        escape(sp.entity_id),
        escape(who.name_id),
    )
}

/// `endpoint` with `SAMLRequest` carrying `xml` deflated, base64 and URL-encoded; `&` joins it
/// when the endpoint already has a query, as stock does.
///
/// # Errors
///
/// Deflating failed (it does not for in-memory output).
pub fn redirect(endpoint: &str, xml: &str) -> Result<String, String> {
    let mut deflate =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    deflate
        .write_all(xml.as_bytes())
        .map_err(|e| e.to_string())?;
    let deflated = deflate.finish().map_err(|e| e.to_string())?;
    let encoded = STANDARD.encode(deflated);
    let join = if endpoint.contains('?') && !endpoint.ends_with('?') {
        '&'
    } else {
        '?'
    };
    let base = endpoint.strip_suffix('?').unwrap_or(endpoint);
    // ALLOC: one URL, bounded by the request's few fields.
    Ok(format!("{base}{join}SAMLRequest={}", form_encode(&encoded)))
}

/// The challenge header: stock's `X-Security-IdP` with the values quoted as `escapeJava` does.
#[must_use]
pub fn challenge(location: &str, request_id: &str) -> String {
    format!(
        "X-Security-IdP realm=\"OpenSearch Security\" location=\"{}\" requestId=\"{}\"",
        escape_java(location),
        escape_java(request_id)
    )
}

/// Java's `URLEncoder.encode(_, UTF-8)`: unreserved `*-._` and alphanumerics kept, space `+`.
#[must_use]
pub fn form_encode(text: &str) -> String {
    // ALLOC: at most three bytes out for each byte in.
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(char::from(b));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// commons-text `escapeJava`: quote, backslash and control characters escaped, and every
/// other character below space or above DEL as `\uXXXX` UTF-16 units.
#[must_use]
pub fn escape_java(text: &str) -> String {
    // ALLOC: at most six bytes out for each UTF-16 unit in.
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ' '..='\u{7f}' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04X}"));
                }
            }
        }
    }
    out
}

/// Text escaped for an XML attribute value or element content.
#[must_use]
pub fn escape(text: &str) -> String {
    // ALLOC: at most six bytes out for each byte in.
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod tests;
