//! Checking the signature of a JSON Web Token against the one configured
//! key ([ADR 0091](../../../docs/adr/0091-jwt-authentication-carries-an-identity-with-backend-roles.md)).
//!
//! The key decides the algorithm; the token's own `alg` is only compared
//! with it. The claims are judged by `oss_coordinator::security::claims`.

use std::sync::Arc;

use oss_coordinator::security::{Claims, MAX_TOKEN_BYTES, Rules, claims, header_parts};

use crate::security_auth::Refusal;
use crate::security_oidc::Live;
use oss_rest::Identity;
use ring::{hmac, signature};

/// Seconds since the epoch.
pub type WallClock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Now, in seconds since the epoch; 0 for a clock before it.
pub fn wall_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The key a token is checked with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// An HMAC secret.
    Secret(Vec<u8>),
    /// An RSA public key, as PKCS#1 DER.
    Rsa(Vec<u8>),
    /// A P-256 public point.
    P256(Vec<u8>),
    /// A P-384 public point.
    P384(Vec<u8>),
}

/// Where a domain's keys come from.
enum Source {
    /// The configured keys, tried in order.
    Fixed(Vec<Key>),
    /// The keys an identity provider published, kept fresh in the background.
    Live(Arc<Live>),
}

/// A configured JWT domain.
pub struct Jwt {
    source: Source,
    rules: Rules,
    now: WallClock,
}

// ARITH: bytes inside the matched ranges, so each subtraction is non-negative.
#[allow(clippy::arithmetic_side_effects)]
fn sextet(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes base64 in either alphabet, with or without padding.
// ARITH: at most 8 KiB of input; `acc` keeps 24 bits and `bits` stays under 14.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn decode(text: &[u8]) -> Option<Vec<u8>> {
    let text: Vec<u8> = text
        .iter()
        .copied()
        .filter(|b| !matches!(b, b'=' | b'\n' | b'\r' | b' '))
        .collect();
    // ALLOC: the decoded token or key, at most MAX_TOKEN_BYTES.
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in &text {
        acc = ((acc << 6) | u32::from(sextet(b)?)) & 0xff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// One DER element: its tag, its content and what follows it.
fn der(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

const RSA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const P256_OID: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
const P384_OID: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];

impl Key {
    /// An HMAC secret from its base64 text; at least 32 bytes.
    ///
    /// # Errors
    ///
    /// A message when it is not base64 or is too short.
    pub fn secret(text: &str) -> Result<Self, String> {
        let bytes = decode(text.trim().as_bytes())
            .ok_or_else(|| "OSS_SECURITY_JWT_KEY is not base64".to_owned())?;
        if bytes.len() < 32 {
            return Err("OSS_SECURITY_JWT_KEY is at least 32 bytes".to_owned());
        }
        Ok(Self::Secret(bytes))
    }

    /// A public key from a PEM (`BEGIN PUBLIC KEY`, RSA or P-256 or P-384).
    ///
    /// # Errors
    ///
    /// A message when it is not such a PEM.
    pub fn public(pem: &str) -> Result<Self, String> {
        let bad = || {
            "OSS_SECURITY_JWT_PUBLIC_KEY is not a PEM public key (RSA, P-256 or P-384)".to_owned()
        };
        let body: String = pem
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .collect::<Vec<_>>()
            .concat();
        if !pem.contains("BEGIN PUBLIC KEY") {
            return Err(bad());
        }
        let spki = decode(body.as_bytes()).ok_or_else(bad)?;
        let (_, outer, _) = der(&spki).ok_or_else(bad)?;
        let (_, algorithm, rest) = der(outer).ok_or_else(bad)?;
        let (_, key, _) = der(rest).ok_or_else(bad)?;
        let key = key
            .split_first()
            .filter(|(unused, _)| **unused == 0)
            .ok_or_else(bad)?
            .1;
        let (_, oid, params) = der(algorithm).ok_or_else(bad)?;
        // ALLOC: one key, once, at start.
        let key = key.to_vec();
        if oid == RSA_OID {
            return Ok(Self::Rsa(key));
        }
        if oid == EC_OID {
            let (_, curve, _) = der(params).ok_or_else(bad)?;
            return match curve {
                c if c == P256_OID => Ok(Self::P256(key)),
                c if c == P384_OID => Ok(Self::P384(key)),
                _ => Err(bad()),
            };
        }
        Err(bad())
    }
}

/// The token a JWT header's `value` carries: the value with an optional case-insensitive
/// `Bearer ` prefix removed; `None` for a `Basic` value or an empty one, which carry none.
#[must_use]
pub fn token_in(value: &str) -> Option<&str> {
    let value = value.trim();
    let scheme = |name: &str| {
        value
            .get(..name.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(name))
    };
    if scheme("basic ") {
        return None;
    }
    let token = if scheme("bearer ") {
        value.get("bearer ".len()..).unwrap_or_default().trim()
    } else {
        value
    };
    (!token.is_empty()).then_some(token)
}

/// The most keys a domain holds.
pub const MAX_KEYS: usize = 8;

impl Key {
    /// Every public key of a PEM text holding one or more `BEGIN PUBLIC KEY` blocks; any block
    /// that is not one fails.
    ///
    /// # Errors
    ///
    /// A message when a block is not a public key, or there are none.
    pub fn public_all(pem: &str) -> Result<Vec<Self>, String> {
        let blocks: Vec<&str> = pem.split("-----BEGIN ").skip(1).collect();
        if blocks.is_empty() || blocks.len() > MAX_KEYS {
            return Err(format!(
                "OSS_SECURITY_JWT_PUBLIC_KEY holds 1 to {MAX_KEYS} PEM public keys"
            ));
        }
        blocks
            .iter()
            .map(|b| Self::public(&format!("-----BEGIN {b}")))
            .collect()
    }
}

enum Check {
    Hmac(hmac::Algorithm),
    Rsa(&'static signature::RsaParameters),
    Ec(&'static signature::EcdsaVerificationAlgorithm),
}

fn check_for(key: &Key, alg: &str) -> Option<Check> {
    match (key, alg) {
        (Key::Secret(k), "HS256") if k.len() >= 32 => Some(Check::Hmac(hmac::HMAC_SHA256)),
        (Key::Secret(k), "HS384") if k.len() >= 48 => Some(Check::Hmac(hmac::HMAC_SHA384)),
        (Key::Secret(k), "HS512") if k.len() >= 64 => Some(Check::Hmac(hmac::HMAC_SHA512)),
        (Key::Rsa(_), "RS256") => Some(Check::Rsa(&signature::RSA_PKCS1_2048_8192_SHA256)),
        (Key::Rsa(_), "RS384") => Some(Check::Rsa(&signature::RSA_PKCS1_2048_8192_SHA384)),
        (Key::Rsa(_), "RS512") => Some(Check::Rsa(&signature::RSA_PKCS1_2048_8192_SHA512)),
        (Key::P256(_), "ES256") => Some(Check::Ec(&signature::ECDSA_P256_SHA256_FIXED)),
        (Key::P384(_), "ES384") => Some(Check::Ec(&signature::ECDSA_P384_SHA384_FIXED)),
        _ => None,
    }
}

/// Whether `sig` signs `message` under `key` by the algorithm `alg` names.
fn signed(key: &Key, alg: &str, message: &[u8], sig: &[u8]) -> bool {
    match (check_for(key, alg), key) {
        (Some(Check::Hmac(alg)), Key::Secret(k)) => {
            hmac::verify(&hmac::Key::new(alg, k), message, sig).is_ok()
        }
        (Some(Check::Rsa(p)), Key::Rsa(k)) => signature::UnparsedPublicKey::new(p, k)
            .verify(message, sig)
            .is_ok(),
        (Some(Check::Ec(a)), Key::P256(k) | Key::P384(k)) => {
            signature::UnparsedPublicKey::new(a, k)
                .verify(message, sig)
                .is_ok()
        }
        _ => false,
    }
}

impl Jwt {
    /// A domain with `key` and `rules`, reading the time from `now`.
    pub fn new(key: Key, rules: Rules, now: WallClock) -> Self {
        Self::keys(vec![key], rules, now)
    }

    /// A domain with `keys`, tried in order, and `rules`, reading the time from `now`.
    pub fn keys(keys: Vec<Key>, rules: Rules, now: WallClock) -> Self {
        Self {
            source: Source::Fixed(keys),
            rules,
            now,
        }
    }

    /// A domain whose keys are the ones `live` holds.
    pub fn live(live: Arc<Live>, now: WallClock) -> Self {
        Self {
            rules: live.rules().clone(),
            source: Source::Live(live),
            now,
        }
    }

    /// The claims of `token` when it is signed by the key and acceptable at
    /// the current time; `None` for any reason at all.
    // ARITH: the three parts are slices of `token`, so their lengths sum to at most its length.
    #[allow(clippy::arithmetic_side_effects)]
    pub fn verify(&self, token: &str) -> Option<Claims> {
        if token.len() > MAX_TOKEN_BYTES {
            return None;
        }
        let mut parts = token.split('.');
        let (header, payload, sig) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let (alg, kid) = header_parts(&decode(header.as_bytes())?)?;
        let sig = decode(sig.as_bytes())?;
        let message = &token.as_bytes()[..header.len() + 1 + payload.len()];
        let now = (self.now)();
        match &self.source {
            // Only keys whose algorithm the token names are tried, so a public key is never
            // taken for an HMAC secret.
            Source::Fixed(keys) => keys
                .iter()
                .any(|key| signed(key, &alg, message, &sig))
                .then(|| claims(&decode(payload.as_bytes())?, &self.rules, now))?,
            Source::Live(live) => {
                let set = live.current();
                let mut named = false;
                for (key_id, key) in &set.keys {
                    if kid.is_some() && kid != *key_id {
                        continue;
                    }
                    named = true;
                    if signed(key, &alg, message, &sig) {
                        return claims(&decode(payload.as_bytes())?, &set.rules, now);
                    }
                }
                if !named {
                    live.ask(now);
                }
                None
            }
        }
    }
}

impl crate::security_auth::Authenticator {
    /// A token user with its directory roles added, when token users are looked up.
    fn token_roles(&self, identity: Arc<Identity>) -> Arc<Identity> {
        let name = identity.name().to_owned();
        self.with_roles_of(self.token_kind(), &name, identity)
    }

    /// Admits a request by its credentials. With a custom JWT header (`token_header` is
    /// `Some`), that header's value is a token and `Authorization` is basic only; without one,
    /// `Authorization` is basic or bearer. Only a request with neither falls back to the token
    /// in the URL parameter, if any.
    ///
    /// # Errors
    ///
    /// [`Refusal`].
    pub fn admit_request(
        &self,
        authorization: Option<&str>,
        token_header: Option<Option<&str>>,
        url_token: Option<&str>,
    ) -> Result<Arc<Identity>, Refusal> {
        match token_header {
            Some(Some(value)) => {
                let token = token_in(value).ok_or(Refusal::Unauthorized)?;
                return self.admit_token(token).map(|i| self.token_roles(i));
            }
            Some(None) if authorization.is_some() => return self.admit_basic(authorization),
            None if authorization.is_some() => {
                let bearer = authorization.is_some_and(|a| {
                    a.get(..7)
                        .is_some_and(|s| s.eq_ignore_ascii_case("bearer "))
                });
                let identity = self.admit_identity(authorization)?;
                return Ok(if bearer {
                    self.token_roles(identity)
                } else {
                    identity
                });
            }
            _ => {}
        }
        match url_token {
            Some(token) => self.admit_token(token).map(|i| self.token_roles(i)),
            None => Err(Refusal::Unauthorized),
        }
    }
}

/// The domain `settings` describe. With `start`, a provider's keys are
/// fetched by a task that starts now.
pub fn domain(
    settings: &crate::security_setting::JwtSettings,
    fetch: &crate::security_fetch::Fetch,
    now: &crate::security_jwt::WallClock,
    start: bool,
) -> Jwt {
    use crate::security_setting::Keys;
    match &settings.keys {
        Keys::Fixed(key) => Jwt::new(key.clone(), settings.rules.clone(), Arc::clone(now)),
        Keys::Several(keys) => Jwt::keys(keys.clone(), settings.rules.clone(), Arc::clone(now)),
        Keys::Discovered(discovery) => {
            let live = crate::security_oidc::Live::new(
                discovery.clone(),
                settings.rules.clone(),
                Arc::clone(fetch),
                Arc::clone(now),
            );
            if start {
                live.spawn();
            }
            Jwt::live(live, Arc::clone(now))
        }
    }
}
