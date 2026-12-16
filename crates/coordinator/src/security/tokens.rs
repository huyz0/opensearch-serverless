//! API tokens: one stored document each in the `security/settings/` set,
//! named `tok-<id>`, so a create is one conditional write and a revoke is one
//! delete, never a read-modify-write of a shared list
//! ([ADR 0172](../../../../docs/adr/0172-on-behalf-of-and-api-tokens.md)).
//!
//! A document holds the SHA-256 of the secret, never the secret.

use oss_doc::mapping::json::{Json, parse, write_str};

use super::{Answer, Role};

pub mod permissions;

pub use permissions::Lists;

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
    /// Stock's permission lists, held as the token's own role besides its backend roles.
    pub permissions: Lists,
    /// The role [`ApiToken::permissions`] grant, read once when the token is; none when empty.
    pub role: Option<Role>,
    /// The branch deployment that issued it, `None` for a source or plain
    /// cluster: a token admits only on the deployment that issued it, so a
    /// fork does not carry working credentials (ADR 0216).
    pub deployment: Option<String>,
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
    /// Stock's `cluster_permissions` and `index_permissions`.
    pub permissions: Lists,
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
/// `roles`, optional stock `cluster_permissions` and `index_permissions`, and
/// an optional lifetime: `expiration` in milliseconds or stock's
/// `duration_seconds`, not both; or that holds any other key.
pub fn parse_request(body: &[u8]) -> Result<NewToken, Answer> {
    let Ok(Json::Obj(members)) = parse(body) else {
        return Err(bad("the body is not a JSON object"));
    };
    // ALLOC: one request's roles, at most the 4 KiB body.
    let (mut name, mut roles, mut lifetime) = (None, Vec::new(), None);
    let mut permissions = Lists::default();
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
            ("expiration", Json::Num(n)) if lifetime.is_none() => {
                lifetime = Some(
                    n.parse::<u64>()
                        .map_err(|_| bad("expiration is a whole number of milliseconds"))?,
                );
            }
            ("duration_seconds", Json::Num(n)) if lifetime.is_none() => {
                let secs =
                    n.parse::<u64>().ok().filter(|s| *s > 0).ok_or_else(|| {
                        bad("duration_seconds is a whole number of seconds above 0")
                    })?;
                lifetime = Some(secs.saturating_mul(1000));
            }
            ("expiration" | "duration_seconds", Json::Num(_)) => {
                return Err(bad("send expiration or duration_seconds once"));
            }
            ("cluster_permissions", value) if permissions.cluster.is_empty() => {
                permissions.read_cluster(&value).map_err(|e| bad(&e))?;
            }
            ("index_permissions", value) if permissions.index.is_empty() => {
                permissions.read_index(&value).map_err(|e| bad(&e))?;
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
    if lifetime == Some(0) {
        return Err(bad("expiration is above 0"));
    }
    if lifetime.is_some_and(|l| l > MAX_LIFETIME_MILLIS) {
        return Err(bad("expiration is at most 365 days"));
    }
    Ok(NewToken {
        name,
        roles,
        lifetime,
        permissions,
    })
}

impl ApiToken {
    /// The stored document.
    #[must_use]
    pub fn to_stored(&self) -> String {
        // ALLOC: one document, under 8 KiB (lists bounded by the 4 KiB request).
        let mut roles = String::new();
        for (i, r) in self.roles.iter().enumerate() {
            if i > 0 {
                roles.push(',');
            }
            write_str(&mut roles, r);
        }
        // ALLOC: one document, under 8 KiB (lists bounded by the 4 KiB request).
        let (mut name, mut creator) = (String::new(), String::new());
        write_str(&mut name, &self.name);
        write_str(&mut creator, &self.creator);
        let expires = self
            .expires
            // ALLOC: one document, under 8 KiB (lists bounded by the 4 KiB request).
            .map_or_else(|| "null".to_owned(), |e| e.to_string());
        let lists = if self.permissions.is_empty() {
            String::new()
        } else {
            let mut text = Json::Obj(self.permissions.to_members()).to_json();
            text.pop();
            text.replace_range(..1, ",");
            text
        };
        let deployment = self.deployment.as_ref().map_or_else(String::new, |d| {
            // ALLOC: one document, under 8 KiB (a deployment id is a short prefix).
            let mut text = String::from(r#","deployment":"#);
            write_str(&mut text, d);
            text
        });
        // ALLOC: one document, at most 8 KiB.
        format!(
            r#"{{"id":"{}","name":{name},"creator":{creator},"roles":[{roles}],"created":{},"expires":{expires},"hash":"{}"{deployment}{lists}}}"#,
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
        let mut permissions = Lists::default();
        if let Some(value) = doc.get("cluster_permissions") {
            permissions.read_cluster(value).ok()?;
        }
        if let Some(value) = doc.get("index_permissions") {
            permissions.read_index(value).ok()?;
        }
        let role = (!permissions.is_empty()).then(|| permissions.role());
        let deployment = match doc.get("deployment") {
            None => None,
            Some(Json::Str(d)) => Some(d.clone()),
            Some(_) => return None,
        };
        Some(Self {
            id,
            name: text("name")?,
            creator: text("creator")?,
            roles,
            created: millis("created")??,
            expires: millis("expires")?,
            hash,
            permissions,
            role,
            deployment,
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
