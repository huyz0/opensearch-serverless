//! Index create through the member (spec `docs/specs/stock-rest`, step 3):
//! a create naming the storage mode setting becomes a stock create the
//! Java manager takes, with the mode's marker, the settings record the
//! stock catalog reads (written first), `auto_expand_replicas: 0-all` and
//! a zero `delayed_timeout`, so the index's copies live on the Rust nodes
//! serving its mode. Every other create goes on as sent.

use std::collections::{BTreeMap, BTreeSet};

use oss_rest::{Exception, Method, Request, RestError, decode_component};
use serde_json::{Map, Value};

use super::super::catalog::marker::{self, RECORD_KEY, SERVERLESS_PREFIX, Storage};

/// The largest create body read here: a larger one goes on as it streams,
/// unless what was read of it names a serverless setting.
pub(crate) const MAX_BODY: usize = 128 << 10;
/// The made body's most bytes past the body read: the marker, the record
/// key and the layout settings.
pub(crate) const REWRITE_EXTRA: usize = 1 << 10;
/// What a create holds for each byte of a body it parses: the bytes, their
/// parse (an array of one-digit numbers is about 16 times its text, 32
/// with a vector's growth), and the body sent on.
pub(crate) const HELD_PER_BYTE: usize = 40;
/// Every serverless index's copies follow its Rust nodes.
pub(crate) const AUTO_EXPAND: (&str, &str) = ("index.auto_expand_replicas", "0-all");
/// A copy on a Rust node that left is rebuilt elsewhere at once.
pub(crate) const DELAYED: (&str, &str) = ("index.unassigned.node_left.delayed_timeout", "0");
/// The most bytes the settings' keys may take, flattened: a long key over
/// many short leaves would otherwise grow with the square of the body.
pub(crate) const MAX_KEY_BYTES: usize = 2 * MAX_BODY;
/// The keys a create body may hold, as Java's create reads it.
const BODY_KEYS: [&str; 3] = ["settings", "mappings", "aliases"];

/// The index `req` creates, decoded, when it is a create: `PUT /<name>`
/// (one trailing `/` allowed), one path segment, not an API (`_bulk` and
/// the like), with a JSON body.
pub(crate) fn target(req: &Request<'_>) -> Option<String> {
    if req.method() != Method::Put {
        return None;
    }
    let raw = req.raw_path().strip_prefix('/')?;
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    if raw.is_empty() || raw.contains('/') {
        return None;
    }
    let name = decode_component(raw, false).ok()?;
    let json = req
        .header("content-type")
        .is_some_and(|t| t.to_ascii_lowercase().contains("json"));
    (json && !name.starts_with('_')).then(|| name.into_owned())
}

/// A create body, as read here.
pub(crate) enum Read {
    /// All of it.
    Whole(Vec<u8>),
    /// Its first bytes: the rest is larger than [`MAX_BODY`] and unread.
    Start(Vec<u8>),
}

/// Reads `req`'s body, at most [`MAX_BODY`] bytes (and one chunk past),
/// reserved before it is kept.
///
/// # Errors
///
/// The body failing, or the request-body pool full.
pub(crate) fn read(req: &mut Request<'_>) -> Result<Read, RestError> {
    let bound = u64::try_from(MAX_BODY).unwrap_or(u64::MAX);
    if req.body().declared_length().is_some_and(|n| n > bound) {
        return Ok(Read::Start(Vec::new()));
    }
    let size = req
        .body()
        .declared_length()
        .map_or(MAX_BODY, |n| usize::try_from(n).unwrap_or(MAX_BODY));
    req.body().reserve(size)?;
    // ALLOC: a create body, at most MAX_BODY bytes, reserved first.
    let mut body = Vec::new();
    while body.len() < MAX_BODY {
        let Some(chunk) = req.body().next_chunk()? else {
            return Ok(Read::Whole(body));
        };
        body.extend_from_slice(chunk);
    }
    Ok(Read::Start(body))
}

/// Whether `bytes` may name a serverless setting: a cheap look before a
/// parse, so a stock create is never parsed here.
pub(crate) fn mentions(bytes: &[u8]) -> bool {
    bytes
        .windows(b"serverless".len())
        .any(|w| w == b"serverless")
}

/// One setting of a create body.
struct Leaf {
    /// The key as the body names it, nesting joined by dots.
    given: String,
    /// The key with its `index.` prefix, as stock reads it.
    key: String,
    value: Value,
}

/// A create body that names a storage mode.
pub(crate) struct Create {
    doc: Map<String, Value>,
    leaves: Vec<Leaf>,
}

impl Create {
    /// The create in `body`, if it names an `index.serverless.*` setting;
    /// `None` for anything else, which goes on as sent: not a JSON object,
    /// settings that are not an object, or no serverless setting.
    ///
    /// # Errors
    ///
    /// A serverless create with a key Java's create does not take, or a
    /// setting given twice.
    pub(crate) fn read(body: &[u8]) -> Result<Option<Self>, RestError> {
        // ALLOC: the parsed body, of at most MAX_BODY bytes; HELD_PER_BYTE reserved by the caller.
        let Ok(Value::Object(mut doc)) = serde_json::from_slice::<Value>(body) else {
            return Ok(None);
        };
        let Some(Value::Object(settings)) = doc.remove("settings") else {
            return Ok(None);
        };
        let mut leaves = Vec::new();
        let mut budget = MAX_KEY_BYTES;
        if !flatten(settings, &mut String::new(), &mut leaves, &mut budget) {
            return Err(refused(format!(
                "the settings' keys are over {MAX_KEY_BYTES} bytes flattened"
            )));
        }
        if !leaves
            .iter()
            .any(|leaf| leaf.key.starts_with(SERVERLESS_PREFIX))
        {
            return Ok(None);
        }
        if let Some(key) = doc.keys().find(|k| !BODY_KEYS.contains(&k.as_str())) {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "parsing_exception",
                    format!("unknown key [{key}] for create index"),
                ),
            ));
        }
        // ALLOC: one key a setting, once a create.
        let mut seen = BTreeSet::new();
        if let Some(leaf) = leaves.iter().find(|leaf| !seen.insert(leaf.key.as_str())) {
            return Err(refused(format!("duplicate settings key [{}]", leaf.given)));
        }
        Ok(Some(Self { doc, leaves }))
    }

    /// Refuses what a stock create may not set: an `index.serverless.*`
    /// setting other than the storage mode, and the copies' layout set
    /// otherwise than the mode sets it (`null` leaves it to the mode).
    ///
    /// # Errors
    ///
    /// The first such setting, named.
    pub(crate) fn narrow(&self) -> Result<(), RestError> {
        for leaf in &self.leaves {
            if *java_key(&leaf.given) >= *PROBE_KEY {
                return Err(refused(format!(
                    "[{}] sorts after [{PROBE_KEY}], which Java must judge last; it cannot be \
                     set when an index is created with [{}]",
                    leaf.given,
                    marker::mode_key()
                )));
            }
            if leaf.key.starts_with(SERVERLESS_PREFIX) && leaf.key != marker::mode_key() {
                return Err(refused(format!(
                    "[{}] cannot be set when an index is created on a stock cluster; \
                     only [{}] can",
                    leaf.given,
                    marker::mode_key()
                )));
            }
            for (key, want) in [AUTO_EXPAND, DELAYED] {
                let same = leaf.value.is_null()
                    || text(&leaf.value) == want
                    || (key == DELAYED.0 && zero(&leaf.value));
                if leaf.key == key && !same {
                    return Err(refused(format!(
                        "[{}] is [{}]: an index with [{}] has [{key}] [{want}]",
                        leaf.given,
                        text(&leaf.value),
                        marker::mode_key()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Every setting as text, keys as given, for the catalog's split.
    pub(crate) fn pairs(&self) -> Vec<(String, String)> {
        // ALLOC: one pair a setting of the body, once a create.
        self.leaves
            .iter()
            .map(|leaf| (leaf.given.clone(), text(&leaf.value)))
            .collect()
    }

    /// The body sent to the Java node: settings flat, the serverless ones
    /// out, the mode's marker, `record` naming its settings record, and the
    /// copies' layout in; a `probe` adds [`PROBE_KEY`], which Java refuses
    /// only once it has authorized the create.
    ///
    /// # Errors
    ///
    /// The body not written, which cannot happen for a parsed one.
    pub(crate) fn body(
        &self,
        storage: Storage,
        record: &str,
        probe: bool,
    ) -> Result<Vec<u8>, RestError> {
        let extra = [
            (storage.marker(), Value::String("true".to_owned())),
            (RECORD_KEY, Value::String(record.to_owned())),
            (AUTO_EXPAND.0, Value::String(AUTO_EXPAND.1.to_owned())),
            (DELAYED.0, Value::String(DELAYED.1.to_owned())),
            (PROBE_KEY, Value::Bool(true)),
        ];
        let extra = if probe { &extra[..] } else { &extra[..4] };
        // Borrowed, so neither the body's other keys nor its settings are
        // copied: what a create holds stays its bytes, one parse and the
        // body sent on, as HELD_PER_BYTE counts.
        // ALLOC: one entry a setting, once a probe and once a create.
        let mut settings: BTreeMap<&str, &Value> = BTreeMap::new();
        for leaf in &self.leaves {
            if !leaf.key.starts_with(SERVERLESS_PREFIX)
                && leaf.key != AUTO_EXPAND.0
                && leaf.key != DELAYED.0
            {
                settings.insert(&leaf.given, &leaf.value);
            }
        }
        for (key, value) in extra {
            settings.insert(key, value);
        }
        let failed = |e: serde_json::Error| {
            RestError::exception(
                500,
                Exception::new("stock_create_failed_exception", e.to_string()),
            )
        };
        // ALLOC: the body sent on, about the size of the one read.
        let mut out = Vec::new();
        out.push(b'{');
        for (key, value) in &self.doc {
            serde_json::to_writer(&mut out, key).map_err(failed)?;
            out.push(b':');
            serde_json::to_writer(&mut out, value).map_err(failed)?;
            out.push(b',');
        }
        out.extend_from_slice(b"\"settings\":");
        serde_json::to_writer(&mut out, &settings).map_err(failed)?;
        out.push(b'}');
        Ok(out)
    }
}

/// The leaves of `settings`, nesting joined by dots, taken by value, each
/// key's bytes taken from `budget` three times (as given, prefixed, and
/// as the catalog's pair): `false` once it runs out.
fn flatten(
    settings: Map<String, Value>,
    prefix: &mut String,
    out: &mut Vec<Leaf>,
    budget: &mut usize,
) -> bool {
    for (name, value) in settings {
        let start = prefix.len();
        if start > 0 {
            prefix.push('.');
        }
        prefix.push_str(&name);
        match value {
            Value::Object(inner) => {
                if !flatten(inner, prefix, out, budget) {
                    return false;
                }
            }
            leaf => {
                let cost = prefix.len().saturating_add(8).saturating_mul(3);
                let Some(left) = budget.checked_sub(cost) else {
                    return false;
                };
                *budget = left;
                let key = if prefix.starts_with("index.") {
                    prefix.clone()
                } else {
                    format!("index.{prefix}")
                };
                // ALLOC: one leaf a setting of the body, its keys within MAX_KEY_BYTES.
                out.push(Leaf {
                    given: prefix.clone(),
                    key,
                    value: leaf,
                });
            }
        }
        prefix.truncate(start);
    }
    true
}

/// A setting's value as stock reads it: a string as is, anything else as
/// its JSON.
fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Whether a time value is zero: `0`, or zeros with one of Java's time
/// units (`0s`, `0ms`, ...).
fn zero(value: &Value) -> bool {
    const UNITS: [&str; 8] = ["", "nanos", "micros", "ms", "s", "m", "h", "d"];
    let t = text(value);
    let digits = t.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = &t[digits.len()..];
    !digits.is_empty() && digits.bytes().all(|b| b == b'0') && UNITS.contains(&unit)
}

/// Refuses an index name Java's create would refuse, as Java names it,
/// so no record is written for it.
///
/// # Errors
///
/// The name not valid.
pub(crate) fn valid_name(name: &str) -> Result<(), RestError> {
    const FORBIDDEN: [char; 10] = ['\\', '/', '*', '?', '"', '<', '>', '|', ' ', ','];
    let why = if name.contains(FORBIDDEN) {
        Some(
            "must not contain the following characters [ , \", *, \\, <, |, ,, >, /, ?]".to_owned(),
        )
    } else if name.contains('#') {
        Some("must not contain '#'".to_owned())
    } else if name.contains(':') {
        Some("must not contain ':'".to_owned())
    } else if name.starts_with(['_', '-', '+']) {
        Some("must not start with '_', '-', or '+'".to_owned())
    } else if name.to_lowercase() != name {
        Some("must be lowercase".to_owned())
    } else if name == "." || name == ".." {
        Some("must not be '.' or '..'".to_owned())
    } else if name.len() > 255 {
        Some(format!("index name is too long, ({} > 255)", name.len()))
    } else {
        None
    };
    match why {
        None => Ok(()),
        Some(why) => Err(RestError::exception(
            400,
            Exception::new(
                "invalid_index_name_exception",
                format!("Invalid index name [{name}], {why}"),
            ),
        )),
    }
}

/// The setting a probe adds: Java refuses it as unknown, but only on the
/// manager, after the node that took the probe authenticated the client and
/// authorized the create (`TransportAction.execute` runs the security
/// filter; `MetadataCreateIndexService.normalizeRequestSetting` validates
/// the settings before any cluster-state task).
///
/// It sorts after every key a serverless create may set ([`Create::narrow`]
/// refuses the others): Java validates the keys in order, reports the first
/// that fails and the rest only as `suppressed`, so a refusal naming the
/// probe key first means no other key failed, even where the answer shows
/// no suppressed list (`http.detailed_errors.enabled: false`).
pub(crate) const PROBE_KEY: &str = "index.~serverless.authorize_only";

/// A setting's key as Java's create normalizes it: `index.` added, except
/// to an archived key and one ending in `*`.
fn java_key(given: &str) -> std::borrow::Cow<'_, str> {
    if given.starts_with("index.") || given.ends_with('*') || given.starts_with("archived.") {
        std::borrow::Cow::Borrowed(given)
    } else {
        std::borrow::Cow::Owned(format!("index.{given}"))
    }
}

/// Whether Java's answer to a probe says it authorized the create: a 400
/// `settings_exception` whose reason is the probe key's unknown setting,
/// and no other refusal (Java reports every failing key, the others as
/// `suppressed`). Any other answer, a 401 or 403 above all, is Java's
/// answer to the create.
///
/// With `http.detailed_errors.enabled: false` Java answers only a summary,
/// `{"error":"SettingsException[unknown setting [<key>] ...]","status":400}`:
/// taken too, as the probe key sorts last. A node other than the manager
/// sums up the transport exception that carried the refusal instead, so the
/// probe goes to the manager first.
pub(crate) fn authorized(status: u16, body: &[u8]) -> bool {
    if status != 400 {
        return false;
    }
    // ALLOC: an answer of at most forward::PROBE_ANSWER bytes, once a create.
    let Ok(answer) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let unknown = format!("unknown setting [{PROBE_KEY}]");
    if let Some(summary) = answer["error"].as_str() {
        return answer["status"] == 400
            && summary
                .strip_prefix("SettingsException[")
                .is_some_and(|rest| rest.starts_with(&unknown));
    }
    let only = |e: &Value| {
        e["type"] == "settings_exception"
            && e["reason"]
                .as_str()
                .is_some_and(|r| r.starts_with(&unknown))
            && e.get("suppressed").is_none()
            && e.get("caused_by").is_none()
    };
    let error = &answer["error"];
    answer["status"] == 400
        && only(error)
        && error["root_cause"]
            .as_array()
            .is_some_and(|causes| causes.len() == 1 && only(&causes[0]))
}

/// A create refused, named.
pub(crate) fn refused(why: String) -> RestError {
    RestError::exception(400, Exception::new("illegal_argument_exception", why))
}

/// A fresh settings record id: 22 hex characters.
///
/// # Errors
///
/// No randomness.
pub(crate) fn record_id() -> Result<String, RestError> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 11];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| {
            RestError::exception(
                500,
                Exception::new(
                    "stock_create_failed_exception",
                    "no randomness for a record id",
                ),
            )
        })?;
    // ALLOC: 22 characters, once a create.
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The create's split through the stock catalog.
///
/// # Errors
///
/// What the catalog refuses, named.
pub(crate) fn split(create: &Create, record: &str) -> Result<marker::CreateSettings, RestError> {
    marker::create_settings(&create.pairs(), record).map_err(|e| refused(e.to_string()))
}

#[cfg(test)]
#[path = "create_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "authorize_tests.rs"]
mod authorize_tests;
