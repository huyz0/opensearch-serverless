//! The editable audit configuration: the stock plugin's `audit` and
//! `compliance` documents, stored as one document and answered in the
//! recorded shape (`fixtures/compat/security-api/security-api.json`).
//!
//! Sinks and their endpoints are node settings, not part of this document
//! ([ADR 0171](../../../../docs/adr/0171-audit-parity-stored-config-and-bounded-sinks.md)).

use oss_doc::mapping::json::{Json, parse, write_str};

use super::Answer;
use super::compliance::{Compliance, check_watched};

/// The longest stored audit configuration.
pub const MAX_AUDIT_BYTES: usize = 32 * 1024;

/// The most names one list in the document may hold.
pub const MAX_LIST: usize = 256;

/// Every category the plugin knows. Only some are raised by this server.
pub const CATEGORIES: [&str; 15] = [
    "BAD_HEADERS",
    "FAILED_LOGIN",
    "MISSING_PRIVILEGES",
    "GRANTED_PRIVILEGES",
    "OPENSEARCH_SECURITY_INDEX_ATTEMPT",
    "SSL_EXCEPTION",
    "AUTHENTICATED",
    "INDEX_EVENT",
    "COMPLIANCE_DOC_READ",
    "COMPLIANCE_DOC_WRITE",
    "COMPLIANCE_EXTERNAL_CONFIG",
    "COMPLIANCE_INTERNAL_CONFIG_READ",
    "COMPLIANCE_INTERNAL_CONFIG_WRITE",
    "CLUSTER_SETTINGS_CHANGED",
    "INDEX_SETTINGS_CHANGED",
];

const DEFAULT: &str = r#"{"audit":{"disabled_categories":["AUTHENTICATED","GRANTED_PRIVILEGES","CLUSTER_SETTINGS_CHANGED","INDEX_SETTINGS_CHANGED"],"disabled_rest_categories":[],"disabled_transport_categories":[],"enable_rest":true,"enable_transport":true,"exclude_sensitive_headers":true,"ignore_headers":[],"ignore_requests":[],"ignore_url_params":[],"ignore_users":["kibanaserver"],"log_request_body":true,"resolve_bulk_requests":false,"resolve_indices":true},"compliance":{"enabled":true,"external_config":false,"internal_config":true,"read_ignore_users":["kibanaserver"],"read_metadata_only":true,"read_watched_fields":{},"write_ignore_users":["kibanaserver"],"write_log_diffs":false,"write_metadata_only":true,"write_watched_indices":[]},"enabled":false}"#;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Flag,
    Strings,
    Categories,
    Watched,
}

const AUDIT_KEYS: [(&str, Shape); 13] = [
    ("disabled_categories", Shape::Categories),
    ("disabled_rest_categories", Shape::Categories),
    ("disabled_transport_categories", Shape::Categories),
    ("enable_rest", Shape::Flag),
    ("enable_transport", Shape::Flag),
    ("exclude_sensitive_headers", Shape::Flag),
    ("ignore_headers", Shape::Strings),
    ("ignore_requests", Shape::Strings),
    ("ignore_url_params", Shape::Strings),
    ("ignore_users", Shape::Strings),
    ("log_request_body", Shape::Flag),
    ("resolve_bulk_requests", Shape::Flag),
    ("resolve_indices", Shape::Flag),
];

const COMPLIANCE_KEYS: [(&str, Shape); 10] = [
    ("enabled", Shape::Flag),
    ("external_config", Shape::Flag),
    ("internal_config", Shape::Flag),
    ("read_ignore_users", Shape::Strings),
    ("read_metadata_only", Shape::Flag),
    ("read_watched_fields", Shape::Watched),
    ("write_ignore_users", Shape::Strings),
    ("write_log_diffs", Shape::Flag),
    ("write_metadata_only", Shape::Flag),
    ("write_watched_indices", Shape::Strings),
];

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

fn check(shape: Shape, key: &str, value: &Json) -> Result<(), Answer> {
    let ok = match (shape, value) {
        (Shape::Flag, Json::Bool(_)) => true,
        (Shape::Watched, value) => return check_watched(value).map_err(bad),
        (Shape::Strings | Shape::Categories, Json::Arr(items)) => {
            items.len() <= MAX_LIST
                && items.iter().all(|i| match i {
                    Json::Str(s) => {
                        s.len() <= 256
                            && (shape != Shape::Categories || CATEGORIES.contains(&s.as_str()))
                    }
                    _ => false,
                })
        }
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        // ALLOC: error path; one message.
        Err(bad(&format!(
            "[{key}] is not a valid audit setting (a boolean, an object, or a list of at most {MAX_LIST} names; categories are the plugin's)"
        )))
    }
}

fn merge(base: &mut Json, over: &Json, keys: &[(&str, Shape)], at: &str) -> Result<(), Answer> {
    let Json::Obj(members) = over else {
        // ALLOC: error path; one message.
        return Err(bad(&format!("[{at}] is not an object")));
    };
    let Json::Obj(into) = base else {
        return Err(bad("the audit configuration is malformed"));
    };
    for (key, value) in members {
        let Some((_, shape)) = keys.iter().find(|(k, _)| k == key) else {
            // ALLOC: error path; one message.
            return Err(bad(&format!("Unrecognized field [{key}] of [{at}]")));
        };
        check(*shape, key, value)?;
        match into.iter_mut().find(|(k, _)| k == key) {
            Some((_, slot)) => *slot = value.clone(),
            // ALLOC: one member, once a write.
            None => into.push((key.clone(), value.clone())),
        }
    }
    Ok(())
}

/// The audit configuration a node holds.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAudit {
    doc: Json,
    compliance: Compliance,
}

impl Eq for StoredAudit {}

fn strings(doc: &Json, section: &str, key: &str) -> Vec<String> {
    match doc.get(section).and_then(|s| s.get(key)) {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: at most MAX_LIST names, once a call.
            .collect(),
        // ALLOC: empty.
        _ => Vec::new(),
    }
}

impl StoredAudit {
    /// The configuration of a `PUT audit/config` body, laid over the
    /// plugin's defaults.
    ///
    /// # Errors
    ///
    /// The `400` of a body that is not JSON, is too long, or names a field,
    /// a category or a value the plugin does not.
    pub fn from_body(body: &[u8]) -> Result<Self, Answer> {
        if body.len() > MAX_AUDIT_BYTES {
            return Err(bad("The audit configuration is too long"));
        }
        let given = parse(body).map_err(|_| bad("Wrong request body"))?;
        let given = given.get("config").cloned().unwrap_or(given);
        let Json::Obj(members) = &given else {
            return Err(bad("Wrong request body"));
        };
        let mut doc = parse(DEFAULT.as_bytes()).map_err(|_| bad("the defaults are malformed"))?;
        for (key, value) in members {
            match key.as_str() {
                "enabled" => {
                    check(Shape::Flag, key, value)?;
                    if let Json::Obj(into) = &mut doc
                        && let Some((_, slot)) = into.iter_mut().find(|(k, _)| k == "enabled")
                    {
                        *slot = value.clone();
                    }
                }
                "audit" | "compliance" => {
                    let keys: &[(&str, Shape)] = if key == "audit" {
                        &AUDIT_KEYS
                    } else {
                        &COMPLIANCE_KEYS
                    };
                    if let Json::Obj(into) = &mut doc
                        && let Some((_, section)) = into.iter_mut().find(|(k, _)| k == key)
                    {
                        merge(section, value, keys, key)?;
                    }
                }
                // ALLOC: error path; one message.
                other => return Err(bad(&format!("Unrecognized field [{other}]"))),
            }
        }
        let compliance = Compliance::compile(&doc).map_err(bad)?;
        Ok(Self { doc, compliance })
    }

    /// The configuration of a stored document; none when it does not check.
    #[must_use]
    pub fn from_stored(bytes: &[u8]) -> Option<Self> {
        Self::from_body(bytes).ok()
    }

    /// The text to store.
    #[must_use]
    pub fn to_stored(&self) -> String {
        self.doc.to_json()
    }

    /// The answer of `GET audit`.
    #[must_use]
    pub fn render(&self) -> String {
        // ALLOC: one answer a request.
        format!(r#"{{"_readonly":[],"config":{}}}"#, self.doc.to_json())
    }

    /// The document as a patch applies to it: the `config` wrapper.
    #[must_use]
    pub fn wrapped(&self) -> Json {
        Json::Obj(vec![("config".to_owned(), self.doc.clone())]) // ALLOC: one answer body, bounded by MAX_AUDIT_BYTES
    }

    /// The compiled compliance configuration, when auditing and compliance
    /// are both on.
    #[must_use]
    pub fn compliance(&self) -> Option<&Compliance> {
        self.enabled()
            .then_some(&self.compliance)
            .filter(|c| c.raises_any())
    }

    /// Whether auditing is on at all.
    #[must_use]
    pub fn enabled(&self) -> bool {
        matches!(self.doc.get("enabled"), Some(Json::Bool(true)))
    }

    /// Whether an event of `category` for `user` is recorded: auditing is
    /// on, REST events are on, the category is not disabled (in either the
    /// general or the REST list), and the user is not ignored.
    #[must_use]
    pub fn records(&self, category: &str, user: Option<&str>) -> bool {
        let flag = |k: &str| {
            matches!(
                self.doc.get("audit").and_then(|a| a.get(k)),
                Some(Json::Bool(true))
            )
        };
        self.enabled()
            && flag("enable_rest")
            && !["disabled_categories", "disabled_rest_categories"]
                .iter()
                .any(|list| {
                    strings(&self.doc, "audit", list)
                        .iter()
                        .any(|c| c == category)
                })
            && user.is_none_or(|u| {
                !strings(&self.doc, "audit", "ignore_users")
                    .iter()
                    .any(|i| i == u)
            })
    }
}
