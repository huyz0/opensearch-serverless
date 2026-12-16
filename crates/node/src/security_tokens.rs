//! API tokens and on-behalf-of tokens
//! ([ADR 0172](../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).
//!
//! An API token is `ost_<id>_<secret>`: the id names a stored document of the
//! security snapshot and the secret is checked by its SHA-256, so a request
//! costs a map probe and one hash, never a store request. An on-behalf-of
//! token is an HS512 JWT signed with a key every node is started with.

use std::sync::Arc;

use oss_coordinator::security::{ApiToken, Config, Rules};
use oss_rest::Identity;
use ring::{digest, hmac, rand::SecureRandom, rand::SystemRandom};

use crate::security_jwt::{Jwt, Key, WallClock, decode};

/// The scheme prefix of an API token.
pub const PREFIX: &str = "ost_";
/// The issuer and audience of an on-behalf-of token.
pub const OBO_ISSUER: &str = "oss-security-obo";
/// The longest an on-behalf-of token lives, in seconds.
pub const OBO_MAX_SECS: u64 = 600;
/// The lifetime when a request names none, in seconds.
pub const OBO_DEFAULT_SECS: u64 = 300;
/// The shortest key, in bytes (HS512).
pub const MIN_KEY_BYTES: usize = 64;

/// A new API token's parts.
pub struct Issued {
    /// The id and so the document's name.
    pub id: String,
    /// The whole token, shown once.
    pub token: String,
    /// The SHA-256 of the secret, hex.
    pub hash: String,
}

fn random_hex(bytes: usize) -> Option<String> {
    let mut buf = vec![0u8; bytes];
    SystemRandom::new().fill(&mut buf).ok()?;
    Some(hex(&buf))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    // ALLOC: one token or hash.
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

fn sha256_hex(text: &str) -> String {
    hex(digest::digest(&digest::SHA256, text.as_bytes()).as_ref())
}

/// A fresh API token: 64 bits of id, 256 bits of secret. `None` when the
/// system has no randomness.
#[must_use]
pub fn issue() -> Option<Issued> {
    let id = random_hex(8)?;
    let secret = random_hex(32)?;
    Some(Issued {
        hash: sha256_hex(&secret),
        token: format!("{PREFIX}{id}_{secret}"),
        id,
    })
}

/// The id and secret of an API-token-shaped `token`.
fn split(token: &str) -> Option<(&str, &str)> {
    let (id, secret) = token.strip_prefix(PREFIX)?.split_once('_')?;
    (oss_coordinator::security::valid_id(id) && secret.len() == 64).then_some((id, secret))
}

/// The id of `token` when it is an API token, for throttling by token.
#[must_use]
pub fn id_of(token: &str) -> Option<&str> {
    split(token).map(|(id, _)| id)
}

/// Whether `token` is shaped like an API token.
#[must_use]
pub fn is_api(token: &str) -> bool {
    token.starts_with(PREFIX)
}

/// Whether two hashes are equal, looking at every byte whatever they hold.
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Who an API `token` is at `now` (milliseconds since the epoch) on
/// `deployment`, or `None`. A token issued on another deployment, such as a
/// source token a fork carried, admits no one (ADR 0216). A miss and a wrong
/// secret cost the same hash and comparison.
#[must_use]
pub fn admit(
    config: &Config,
    token: &str,
    now: u64,
    deployment: Option<&str>,
) -> Option<Arc<Identity>> {
    let (id, secret) = split(token)?;
    let stored = config.api_token(id);
    let decoy = "0".repeat(64);
    let want = stored.map_or(decoy.as_str(), |t| t.hash.as_str());
    let same = same_bytes(sha256_hex(secret).as_bytes(), want.as_bytes());
    let t: &ApiToken =
        stored.filter(|t| same && t.live(now) && t.deployment.as_deref() == deployment)?;
    let name = Arc::from(format!("api_token:{}", t.id));
    Some(match &t.role {
        // ALLOC: one copy of the token's role a request, at most its 4 KiB request's lists.
        Some(role) => Identity::api_token(
            name,
            t.roles.clone(),
            oss_rest::Permissions::new(role.clone()),
        ),
        None => Identity::delegated(name, t.roles.clone()),
    })
}

// ARITH: a chunk is at most three bytes, so every shift is under 24 bits and every index under 4.
#[allow(clippy::arithmetic_side_effects)]
fn encode(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    // ALLOC: one token.
    let mut out = String::with_capacity(bytes.len().saturating_mul(4) / 3 + 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| {
            acc | (u32::from(*b) << (16 - 8 * i as u32))
        });
        let chars = chunk.len().saturating_add(1);
        for i in 0..chars {
            let sextet = usize::try_from((n >> (18 - 6 * i as u32)) & 63).unwrap_or(0);
            out.push(char::from(A[sextet]));
        }
    }
    out
}

/// The on-behalf-of key and the verifiers for it.
pub struct Obo {
    key: Vec<u8>,
    audience: String,
    verifiers: Vec<Jwt>,
}

/// The audience of tokens minted and accepted on `deployment`: the issuer
/// for a source or plain cluster, the issuer and the deployment for a branch,
/// so a token never crosses between a source and its forks (ADR 0216).
fn audience(deployment: Option<&str>) -> String {
    deployment.map_or_else(|| OBO_ISSUER.to_owned(), |d| format!("{OBO_ISSUER}:{d}"))
}

fn rules(audience: &str) -> Rules {
    Rules {
        subject_key: "sub".to_owned(),
        roles_key: Some("er".to_owned()),
        issuer: Some(OBO_ISSUER.to_owned()),
        audience: Some(audience.to_owned()),
        skew: 5,
        max_lifetime: Some(OBO_MAX_SECS),
        require_exp: true,
    }
}

impl Obo {
    /// The key (base64, at least 64 bytes) and an optional previous key that
    /// is still accepted, so a rolling restart can rotate, for tokens of
    /// `deployment` (see [`admit`]).
    ///
    /// # Errors
    ///
    /// A message naming the key that is not base64 or is too short.
    pub fn new(
        current: &str,
        previous: Option<&str>,
        now: WallClock,
        deployment: Option<&str>,
    ) -> Result<Self, String> {
        let audience = audience(deployment);
        let read = |name: &str, text: &str| {
            decode(text.trim().as_bytes())
                .filter(|k| k.len() >= MIN_KEY_BYTES)
                .ok_or_else(|| format!("{name} is base64 of at least {MIN_KEY_BYTES} bytes"))
        };
        let key = read("OSS_SECURITY_OBO_KEY", current)?;
        let mut verifiers = vec![Jwt::new(
            Key::Secret(key.clone()),
            rules(&audience),
            Arc::clone(&now),
        )];
        if let Some(p) = previous {
            let old = read("OSS_SECURITY_OBO_KEY_PREVIOUS", p)?;
            verifiers.push(Jwt::new(Key::Secret(old), rules(&audience), now));
        }
        Ok(Self {
            key,
            audience,
            verifiers,
        })
    }

    /// The user and backend roles `token` vouches for, or `None`.
    #[must_use]
    pub fn verify(&self, token: &str) -> Option<Arc<Identity>> {
        let claims = self.verifiers.iter().find_map(|j| j.verify(token))?;
        Some(Identity::delegated(Arc::from(claims.subject), claims.roles))
    }

    /// A token for `user` with `roles`, valid `secs` seconds from `now`.
    #[must_use]
    pub fn mint(&self, user: &str, roles: &[String], secs: u64, now: u64) -> String {
        let (mut sub, mut list) = (String::new(), String::new());
        oss_doc::mapping::json::write_str(&mut sub, user);
        for (i, r) in roles.iter().enumerate() {
            if i > 0 {
                list.push(',');
            }
            oss_doc::mapping::json::write_str(&mut list, r);
        }
        let header = encode(br#"{"alg":"HS512","typ":"JWT"}"#);
        let mut aud = String::new();
        oss_doc::mapping::json::write_str(&mut aud, &self.audience);
        let payload = encode(
            format!(
                r#"{{"iss":"{OBO_ISSUER}","aud":{aud},"sub":{sub},"er":[{list}],"iat":{now},"nbf":{now},"exp":{}}}"#,
                now.saturating_add(secs)
            )
            .as_bytes(),
        );
        let signing = format!("{header}.{payload}");
        let mac = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA512, &self.key),
            signing.as_bytes(),
        );
        format!("{signing}.{}", encode(mac.as_ref()))
    }
}
