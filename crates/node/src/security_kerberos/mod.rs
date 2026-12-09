//! Kerberos (SPNEGO) authentication: a ticket acceptor over the node's keytab, contacting no KDC
//! ([ADR 0192](../../../../docs/adr/0192-kerberos-by-a-native-ticket-acceptor.md)).

pub mod crypto;
pub mod keytab;
mod replay;
pub mod token;

use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crypto::{USAGE_AP_REQ_AUTHENTICATOR, USAGE_TICKET, decrypt, key_len};
use keytab::Key;
use replay::Replay;

/// The longest `Authorization: Negotiate` value read, in base64 characters.
pub const MAX_HEADER: usize = 64 * 1024;
/// The GSS checksum type of an AP-REQ (RFC 4121).
const GSS_CHECKSUM: i32 = 0x8003;

/// The keytab variable: the path of the node's service keytab, a node-local secret.
pub const KEYTAB_VAR: &str = "OSS_SECURITY_KERBEROS_KEYTAB";
/// The default clock skew, in seconds.
pub const DEFAULT_SKEW_SECS: i64 = crate::security_runtime::DEFAULT_KERBEROS_SKEW_SECS;
/// The longest acceptor principal, in bytes.
pub const MAX_PRINCIPAL_BYTES: usize = 255;

/// The refusal of `value` for the acceptor principals or clock skew setting, or `None`.
#[must_use]
pub fn setting_refusal(key: &str, value: &str) -> Option<String> {
    use crate::security_runtime::{KERBEROS_SKEW, MAX_KERBEROS_PRINCIPALS, kerberos_skew};
    if key == KERBEROS_SKEW {
        return kerberos_skew(value).is_none().then(|| {
            // ALLOC: error path; one message.
            format!(
                "Failed to parse value [{value}] for setting [{key}]: a whole number of s, m or h from 1s to 1h"
            )
        });
    }
    if value.trim().is_empty() {
        // No principal: Kerberos signs nobody in.
        return None;
    }
    // ALLOC: one entry per listed principal, on a settings write.
    let names: Vec<&str> = value.split(',').map(str::trim).collect();
    let bad = names.len() > MAX_KERBEROS_PRINCIPALS
        || names.iter().any(|n| {
            n.is_empty() || n.len() > MAX_PRINCIPAL_BYTES || n.chars().any(char::is_whitespace)
        });
    // ALLOC: error path; one message.
    bad.then(|| {
        format!(
            "[{key}] holds 1 to {MAX_KERBEROS_PRINCIPALS} principals such as HTTP/node.example.com, each of 1 to {MAX_PRINCIPAL_BYTES} bytes"
        )
    })
}

/// Why a token was refused: a fixed reason for the log, never key material.
pub type Refusal = &'static str;

/// The acceptor: the keytab's keys and this node's replay cache.
#[derive(Debug)]
pub struct Acceptor {
    keys: Vec<Key>,
    replay: Mutex<Replay>,
}

/// What an accepted token proves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    /// The client principal's components joined by `/`.
    pub name: String,
    /// The client's realm.
    pub realm: String,
}

impl Accepted {
    /// The principal as stock's acceptor names it, `alice/admin@EXAMPLE.COM`, or without the realm.
    #[must_use]
    pub fn user(&self, strip_realm: bool) -> String {
        if strip_realm {
            // ALLOC: one user name a login.
            self.name.clone()
        } else {
            // ALLOC: one user name a login.
            format!("{}@{}", self.name, self.realm)
        }
    }
}

/// What the acceptor checks against: the acceptor principals and the clock.
#[derive(Debug, Clone, Copy)]
pub struct Check<'a> {
    /// The acceptor principals: `HTTP/host` or `HTTP/host@REALM`.
    pub principals: &'a [String],
    /// The allowed clock difference, in seconds.
    pub skew: i64,
    /// Now, in seconds since the epoch.
    pub now: i64,
}

impl Acceptor {
    /// An acceptor over a keytab's keys.
    #[must_use]
    pub fn new(keys: Vec<Key>) -> Self {
        Self {
            keys,
            replay: Mutex::new(Replay::default()),
        }
    }

    /// An acceptor over the keytab file at `path`.
    ///
    /// # Errors
    ///
    /// The file cannot be read or is refused by [`keytab::parse`].
    pub fn from_file(path: &std::path::Path) -> Result<Self, String> {
        use std::io::Read as _;
        let mut file = std::fs::File::open(path).map_err(|e| format!("{KEYTAB_VAR}: {e}"))?;
        // ALLOC: one keytab of at most MAX_BYTES, plus the byte that shows it is longer, at start.
        let mut bytes = vec![0u8; keytab::MAX_BYTES.saturating_add(1)];
        let mut len = 0;
        while let Some(free) = bytes.get_mut(len..).filter(|f| !f.is_empty()) {
            match file.read(free).map_err(|e| format!("{KEYTAB_VAR}: {e}"))? {
                0 => break,
                n => len = len.saturating_add(n),
            }
        }
        bytes.truncate(len);
        Ok(Self::new(
            keytab::parse(&bytes).map_err(|e| format!("{KEYTAB_VAR}: {e}"))?,
        ))
    }

    /// The keytab's principals, for the log at start.
    #[must_use]
    pub fn principals(&self) -> Vec<String> {
        // ALLOC: one name per key, at most keytab::MAX_ENTRIES, at start.
        let mut names: Vec<String> = self.keys.iter().map(Key::principal).collect();
        names.dedup();
        names
    }

    /// Accepts the base64 value of an `Authorization: Negotiate` header.
    ///
    /// # Errors
    ///
    /// Why the token is refused.
    pub fn accept(&self, header: &str, check: Check<'_>) -> Result<Accepted, Refusal> {
        if header.len() > MAX_HEADER {
            return Err("the token is too long");
        }
        let token = STANDARD
            .decode(header.trim())
            .map_err(|_| "the token is not base64")?;
        let req = token::ap_req(&token).ok_or("the token is not a Kerberos AP-REQ")?;
        let server = req.server.join("/");
        let named = check.principals.iter().any(|p| {
            p == &server
                || p.strip_suffix(req.realm.as_str())
                    .and_then(|p| p.strip_suffix('@'))
                    == Some(server.as_str())
        });
        if !named {
            return Err("the ticket is for a principal this node does not accept for");
        }
        if key_len(req.ticket.etype).is_none() {
            return Err("the ticket's encryption type is not aes128 or aes256-cts-hmac-sha1-96");
        }
        let key = self
            .keys
            .iter()
            .filter(|k| {
                k.name == req.server
                    && k.realm == req.realm
                    && k.etype == req.ticket.etype
                    && req.ticket.kvno.is_none_or(|v| v == k.kvno)
            })
            .max_by_key(|k| k.kvno)
            .ok_or("the keytab has no key of the ticket's principal, version and type")?;
        let plain = decrypt(key.etype, &key.key, USAGE_TICKET, req.ticket.cipher)
            .ok_or("the ticket does not decrypt")?;
        let ticket = token::ticket_part(&plain).ok_or("the ticket does not parse")?;
        if ticket.invalid {
            return Err("the ticket is marked invalid");
        }
        if check.now < ticket.start.saturating_sub(check.skew)
            || check.now > ticket.end.saturating_add(check.skew)
        {
            return Err("the ticket is not valid now");
        }
        if req.authenticator.etype != ticket.key_type || key_len(ticket.key_type).is_none() {
            return Err("the authenticator's encryption type is not the session key's");
        }
        let plain = decrypt(
            ticket.key_type,
            &ticket.key,
            USAGE_AP_REQ_AUTHENTICATOR,
            req.authenticator.cipher,
        )
        .ok_or("the authenticator does not decrypt")?;
        let auth = token::authenticator(&plain).ok_or("the authenticator does not parse")?;
        if auth.time.abs_diff(check.now) > check.skew.unsigned_abs() {
            return Err("the authenticator's time is outside the clock skew");
        }
        if auth.client != ticket.client || auth.realm != ticket.realm {
            return Err("the authenticator names another client than the ticket");
        }
        match &auth.checksum {
            Some((GSS_CHECKSUM, c))
                if c.len() >= 24 && c.get(..4) == Some(&16u32.to_le_bytes()[..]) => {}
            _ => return Err("the authenticator has no GSS checksum"),
        }
        let seen = replay::fingerprint(req.authenticator.cipher);
        self.replay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit(seen, auth.time, check.skew, check.now)?;
        Ok(Accepted {
            name: ticket.client.join("/"),
            realm: ticket.realm,
        })
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(test)]
#[path = "settings_tests.rs"]
mod settings_tests;
