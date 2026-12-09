//! The token a SAML login is exchanged for, as stock's `AuthTokenProcessorHandler` makes it: an
//! HS512 JWT signed with the exchange key, so stock nodes and these accept each other's tokens.

use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use oss_doc::mapping::json::write_str;
use ring::hmac;

/// The claim that names the user.
pub const SUBJECT_CLAIM: &str = "sub";
/// The claim that holds the roles.
pub const ROLES_CLAIM: &str = "roles";

/// Stock's name-id formats and their short names (`SamlNameIdFormat`).
const FORMATS: &[(&str, &str)] = &[
    ("urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified", "u"),
    (
        "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress",
        "email",
    ),
    (
        "urn:oasis:names:tc:SAML:1.1:nameid-format:X509SubjectName",
        "sn",
    ),
    ("urn:oasis:names:tc:SAML:2.0:nameid-format:kerberos", "ker"),
    ("urn:oasis:names:tc:SAML:2.0:nameid-format:entity", "ent"),
    ("urn:oasis:names:tc:SAML:2.0:nameid-format:persistent", "p"),
    ("urn:oasis:names:tc:SAML:2.0:nameid-format:transient", "t"),
];

/// The short name of a name-id format URI; an unknown URI is its own short name.
#[must_use]
pub fn short_format(uri: &str) -> &str {
    FORMATS
        .iter()
        .find(|(u, _)| *u == uri)
        .map_or(uri, |(_, s)| s)
}

/// The URI of a short name; an unknown name is its own URI.
#[must_use]
pub fn format_uri(short: &str) -> &str {
    FORMATS
        .iter()
        .find(|(_, s)| *s == short)
        .map_or(short, |(u, _)| u)
}

/// The fewest bytes an exchange key must decode to.
pub const MIN_KEY_BYTES: usize = 32;

/// The signing key stock derives from `exchange_key`: base64url-decoded, read as UTF-8,
/// right-padded with NUL characters to 64 UTF-16 units (`padSecret` for HS512), and taken as
/// UTF-8 bytes.
///
/// # Errors
///
/// The key is not base64url, does not decode to UTF-8 text, or decodes to fewer than
/// [`MIN_KEY_BYTES`] bytes.
pub fn derive_key(exchange_key: &str) -> Result<Vec<u8>, String> {
    let text = exchange_key.trim();
    // Java's URL decoder takes the text unpadded or correctly padded, nothing in between.
    let engine = if text.ends_with('=') {
        URL_SAFE
    } else {
        URL_SAFE_NO_PAD
    };
    let raw = engine
        .decode(text)
        .map_err(|_| "OSS_SECURITY_SAML_EXCHANGE_KEY is not base64url".to_owned())?;
    // Stock decodes the bytes as UTF-8 and replaces what is not; a key that loses bytes that way,
    // or is short, is refused rather than signed with.
    if std::str::from_utf8(&raw).is_err() {
        return Err(
            "OSS_SECURITY_SAML_EXCHANGE_KEY must decode to UTF-8 text, as stock reads it"
                .to_owned(),
        );
    }
    if raw.len() < MIN_KEY_BYTES {
        return Err(format!(
            "OSS_SECURITY_SAML_EXCHANGE_KEY must decode to at least {MIN_KEY_BYTES} bytes"
        ));
    }
    Ok(stock_key(&raw))
}

/// Stock's derivation from decoded key bytes: read as UTF-8 with bad bytes replaced, right-padded
/// with NUL characters to 64 UTF-16 units, taken as UTF-8 bytes.
/// The key tokens of one IdP are signed with: HMAC-SHA512 of `idp` under the exchange key, so
/// a token minted for one IdP is refused once another is configured.
#[must_use]
pub fn domain_key(exchange: &[u8], idp: &str) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA512, exchange), idp.as_bytes())
        .as_ref()
        // ALLOC: one 64-byte key a domain build.
        .to_vec()
}

pub(super) fn stock_key(raw: &[u8]) -> Vec<u8> {
    let mut key = String::from_utf8_lossy(raw).into_owned();
    let units = key.encode_utf16().count();
    for _ in units..64 {
        key.push('\0');
    }
    key.into_bytes()
}

/// When the token ends: stock's `jwt.expiry`, `<base> [+ <minutes>]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expiry {
    base: Base,
    /// The offset in seconds.
    offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    Auto,
    Now,
    Session,
}

impl Default for Expiry {
    fn default() -> Self {
        Self {
            base: Base::Auto,
            offset: 0,
        }
    }
}

impl Expiry {
    /// Parses `auto`, `now` or `session`, optionally `+ <minutes>`.
    ///
    /// # Errors
    ///
    /// Any other text (stock logs and falls back; here the update is refused).
    pub fn parse(text: &str) -> Result<Self, String> {
        let bad = || {
            format!(
                "plugins.security.saml.jwt.expiry [{text}] is auto, now or session, optionally + <minutes>"
            )
        };
        let (base, offset) = match text.split_once('+') {
            Some((b, o)) => (b.trim(), Some(o.trim())),
            None => (text.trim(), None),
        };
        let base = match base.to_ascii_lowercase().as_str() {
            "auto" => Base::Auto,
            "now" => Base::Now,
            "session" => Base::Session,
            _ => return Err(bad()),
        };
        let offset = match offset {
            None => 0,
            Some(o) => o.parse::<u64>().map_err(|_| bad())?.saturating_mul(60),
        };
        Ok(Self { base, offset })
    }

    /// The `exp` for a login at `now` whose session ends at `session` (seconds).
    ///
    /// # Errors
    ///
    /// `session` base without a `SessionNotOnOrAfter`.
    pub fn at(self, now: u64, session: Option<u64>) -> Result<u64, String> {
        match (self.base, session) {
            (Base::Now, _) => Ok(now.saturating_add(self.offset)),
            (Base::Session, Some(s)) => Ok(s.saturating_add(self.offset)),
            (Base::Session, None) => Err("the response has no SessionNotOnOrAfter".to_owned()),
            (Base::Auto, Some(s)) => Ok(s),
            (Base::Auto, None) => {
                Ok(now.saturating_add(if self.offset > 0 { self.offset } else { 3600 }))
            }
        }
    }
}

/// What a token carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The user.
    pub subject: String,
    /// The NameID, when the subject comes from an attribute.
    pub name_id: Option<String>,
    /// The NameID format's short name.
    pub name_id_format: Option<String>,
    /// The session index.
    pub session_index: Option<String>,
    /// The roles, when a roles attribute is configured.
    pub roles: Option<Vec<String>>,
    /// Not before, seconds.
    pub not_before: u64,
    /// Expiry, seconds.
    pub expires: u64,
}

/// The signed token for `grant`.
#[must_use]
pub fn mint(key: &[u8], grant: &Grant) -> String {
    // ALLOC: one token, bounded by the response's claims.
    let mut payload = String::from("{\"nbf\":");
    payload.push_str(&grant.not_before.to_string());
    payload.push_str(",\"exp\":");
    payload.push_str(&grant.expires.to_string());
    payload.push_str(",\"");
    payload.push_str(SUBJECT_CLAIM);
    payload.push_str("\":");
    write_str(&mut payload, &grant.subject);
    for (claim, value) in [
        ("saml_ni", &grant.name_id),
        ("saml_nif", &grant.name_id_format),
        ("saml_si", &grant.session_index),
    ] {
        if let Some(v) = value {
            payload.push_str(",\"");
            payload.push_str(claim);
            payload.push_str("\":");
            write_str(&mut payload, v);
        }
    }
    if let Some(roles) = &grant.roles {
        payload.push_str(",\"");
        payload.push_str(ROLES_CLAIM);
        payload.push_str("\":[");
        for (i, r) in roles.iter().enumerate() {
            if i > 0 {
                payload.push(',');
            }
            write_str(&mut payload, r);
        }
        payload.push(']');
    }
    payload.push('}');
    let mut token = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS512"}"#);
    token.push('.');
    token.push_str(&URL_SAFE_NO_PAD.encode(payload.as_bytes()));
    let sig = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA512, key), token.as_bytes());
    token.push('.');
    token.push_str(&URL_SAFE_NO_PAD.encode(sig.as_ref()));
    token
}

/// A claim of a token's payload, read without checking: the token was verified by the caller.
#[must_use]
pub fn claim(token: &str, name: &str) -> Option<String> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    match oss_doc::mapping::json::parse(&payload).ok()? {
        oss_doc::mapping::json::Json::Obj(members) => {
            members.into_iter().find_map(|(k, v)| match v {
                oss_doc::mapping::json::Json::Str(s) if k == name => Some(s),
                _ => None,
            })
        }
        _ => None,
    }
}

/// Whether `token`'s header names HS512, the algorithm of an exchanged token.
#[must_use]
pub fn is_hs512(token: &str) -> bool {
    token
        .split('.')
        .next()
        .and_then(|h| URL_SAFE_NO_PAD.decode(h).ok())
        .and_then(|h| oss_coordinator::security::header_parts(&h))
        .is_some_and(|(alg, _)| alg == "HS512")
}

#[cfg(test)]
#[path = "token_tests.rs"]
mod tests;
