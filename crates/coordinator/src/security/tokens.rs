//! API tokens: one stored document each in the `security/settings/` set,
//! named `tok-<id>`, so a create is one conditional write and a revoke is one
//! delete, never a read-modify-write of a shared list
//! ([ADR 0172](../../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).
//!
//! A document holds the SHA-256 of the secret, never the secret.

use oss_doc::mapping::json::{Json, parse, write_str};

use super::Answer;

/// The prefix of a token document's name.
pub const DOC_PREFIX: &str = "tok-";
/// The most API tokens a cluster holds.
pub const MAX_API_TOKENS: usize = 100;
/// The most backend roles one token carries.
pub const MAX_TOKEN_ROLES: usize = 8;
/// The longest backend role of a token, in bytes.
pub const MAX_TOKEN_ROLE_BYTES: usize = 64;
/// The longest token name, in bytes.
pub const MAX_TOKEN_NAME_BYTES: usize = 128;
/// The longest a token may live, in milliseconds (365 days).
pub const MAX_LIFETIME_MILLIS: u64 = 365 * 24 * 3600 * 1000;
/// The most bytes of a request to create a token.
pub const MAX_REQUEST_BYTES: usize = 4096;

/// One API token as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiToken {
    /// The token's id: lowercase hex, 16 characters.
    pub id: String,
    /// What the creator called it.
    pub name: String,
    /// The administrator who made it.
    pub creator: String,
    /// The backend roles the token acts with.
    pub roles: Vec<String>,
    /// Creation, in milliseconds since the epoch.
    pub created: u64,
    /// Expiry, in milliseconds since the epoch, if it expires.
    pub expires: Option<u64>,
    /// The SHA-256 of the secret, lowercase hex.
    pub hash: String,
}

/// What a request to create a token asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewToken {
    /// The token's name.
    pub name: String,
    /// The backend roles it acts with.
    pub roles: Vec<String>,
    /// How long it lives, in milliseconds, if it expires.
    pub lifetime: Option<u64>,
}

fn bad(message: &str) -> Answer {
    // ALLOC: error path; one message.
    let mut text = String::new();
    write_str(&mut text, message);
    Answer {
        status: 400,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"error","reason":{text}}}"#),
    }
}

fn hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The document name of token `id`.
#[must_use]
pub fn doc_name(id: &str) -> String {
    // ALLOC: one name a request.
    format!("{DOC_PREFIX}{id}")
}

/// Whether `id` is a token id this server issues.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    hex(id, 16)
}

/// Reads a request to create a token.
///
/// # Errors
///
/// The `400` for a body that is not one JSON object with a `name`, optional
/// `roles` and optional `expiration` (a lifetime in milliseconds), or that
/// holds a key this server does not honour: stock's `cluster_permissions` and
/// `index_permissions` among them, because a token acts with roles here and
/// a permission list would silently grant nothing.
pub fn parse_request(body: &[u8]) -> Result<NewToken, Answer> {
    let Ok(Json::Obj(members)) = parse(body) else {
        return Err(bad("the body is not a JSON object"));
    };
    // ALLOC: one request's roles, at most the 4 KiB body.
    let (mut name, mut roles, mut lifetime) = (None, Vec::new(), None);
    for (key, value) in members {
        match (key.as_str(), value) {
            ("name", Json::Str(n)) => name = Some(n),
            ("roles", Json::Arr(items)) => {
                for item in items {
                    let Json::Str(role) = item else {
                        return Err(bad("roles holds only strings"));
                    };
                    roles.push(role);
                }
            }
            ("expiration", Json::Num(n)) => {
                lifetime = Some(
                    n.parse::<u64>()
                        .map_err(|_| bad("expiration is a whole number of milliseconds"))?,
                );
            }
            ("cluster_permissions" | "index_permissions", _) => {
                return Err(bad(
                    "a token acts with backend roles here: send roles, not permission lists",
                ));
            }
            // ALLOC: error path; one message.
            _ => return Err(bad(&format!("unknown or mistyped key [{key}]"))),
        }
    }
    let name = name.filter(|n| !n.is_empty() && n.len() <= MAX_TOKEN_NAME_BYTES);
    let Some(name) = name else {
        return Err(bad("name is required and at most 128 bytes"));
    };
    if roles.len() > MAX_TOKEN_ROLES
        || roles
            .iter()
            .any(|r| r.is_empty() || r.len() > MAX_TOKEN_ROLE_BYTES)
    {
        return Err(bad("at most 8 roles of 1 to 64 bytes"));
    }
    if lifetime.is_some_and(|l| l == 0 || l > MAX_LIFETIME_MILLIS) {
        return Err(bad("expiration is at most 365 days"));
    }
    Ok(NewToken {
        name,
        roles,
        lifetime,
    })
}

impl ApiToken {
    /// The stored document.
    #[must_use]
    pub fn to_stored(&self) -> String {
        // ALLOC: one document, at most 1 KiB.
        let mut roles = String::new();
        for (i, r) in self.roles.iter().enumerate() {
            if i > 0 {
                roles.push(',');
            }
            write_str(&mut roles, r);
        }
        // ALLOC: one document, at most 1 KiB.
        let (mut name, mut creator) = (String::new(), String::new());
        write_str(&mut name, &self.name);
        write_str(&mut creator, &self.creator);
        let expires = self
            .expires
            // ALLOC: one document, at most 1 KiB.
            .map_or_else(|| "null".to_owned(), |e| e.to_string());
        // ALLOC: one document, at most 4 KiB.
        format!(
            r#"{{"id":"{}","name":{name},"creator":{creator},"roles":[{roles}],"created":{},"expires":{expires},"hash":"{}"}}"#,
            self.id, self.created, self.hash
        )
    }

    /// The token a stored document holds, or `None` when it does not check
    /// (such a token authenticates no one).
    #[must_use]
    pub fn from_stored(bytes: &[u8]) -> Option<Self> {
        let doc = parse(bytes).ok()?;
        let text = |k: &str| match doc.get(k) {
            Some(Json::Str(s)) => Some(s.clone()),
            _ => None,
        };
        let millis = |k: &str| match doc.get(k) {
            Some(Json::Num(n)) => n.parse::<u64>().ok().map(Some),
            Some(Json::Null) | None => Some(None),
            _ => None,
        };
        let id = text("id").filter(|i| valid_id(i))?;
        let hash = text("hash").filter(|h| hex(h, 64))?;
        let Some(Json::Arr(items)) = doc.get("roles") else {
            return None;
        };
        let roles = items
            .iter()
            .map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        if roles.len() > MAX_TOKEN_ROLES {
            return None;
        }
        Some(Self {
            id,
            name: text("name")?,
            creator: text("creator")?,
            roles,
            created: millis("created")??,
            expires: millis("expires")?,
            hash,
        })
    }

    /// Whether the token is still good at `now` (milliseconds since the epoch).
    #[must_use]
    pub fn live(&self, now: u64) -> bool {
        self.expires.is_none_or(|e| now < e)
    }

    /// The token as listed: everything but the hash.
    #[must_use]
    pub fn render(&self) -> String {
        let doc = self.to_stored();
        match parse(doc.as_bytes()) {
            Ok(Json::Obj(members)) => {
                // ALLOC: one listed token.
                Json::Obj(members.into_iter().filter(|(k, _)| k != "hash").collect()).to_json()
            }
            // ALLOC: unreachable; one empty answer.
            _ => "{}".to_owned(),
        }
    }
}
