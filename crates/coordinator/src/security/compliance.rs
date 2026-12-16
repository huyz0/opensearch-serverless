//! The `compliance` part of the stored audit configuration, compiled once
//! when the document is loaded: which document reads and writes are on
//! record, for whom, and in what detail
//! ([ADR 0193](../../../../docs/adr/0193-compliance-history-per-document-at-the-node-render-seams.md)).

use oss_doc::mapping::json::Json;

/// The most entries `read_watched_fields` may hold, and the most patterns a
/// list in it may hold.
pub const MAX_WATCHED: usize = 256;

/// The longest pattern.
pub const MAX_PATTERN: usize = 256;

/// The prefix of the indices audit events are written to, never watched.
pub const AUDIT_INDEX_PREFIX: &str = "security-auditlog-";

/// A kind of compliance event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A document was read from a watched index.
    DocRead,
    /// A document was written to a watched index.
    DocWrite,
    /// The security configuration was read.
    InternalRead,
    /// The security configuration was written.
    InternalWrite,
    /// The node's own configuration, once a process.
    External,
}

impl Kind {
    /// The category the log names.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::DocRead => "COMPLIANCE_DOC_READ",
            Kind::DocWrite => "COMPLIANCE_DOC_WRITE",
            Kind::InternalRead => "COMPLIANCE_INTERNAL_CONFIG_READ",
            Kind::InternalWrite => "COMPLIANCE_INTERNAL_CONFIG_WRITE",
            Kind::External => "COMPLIANCE_EXTERNAL_CONFIG",
        }
    }

    fn bit(self) -> u8 {
        match self {
            Kind::DocRead => 1,
            Kind::DocWrite => 2,
            Kind::InternalRead => 4,
            Kind::InternalWrite => 8,
            Kind::External => 16,
        }
    }

    const ALL: [Kind; 5] = [
        Kind::DocRead,
        Kind::DocWrite,
        Kind::InternalRead,
        Kind::InternalWrite,
        Kind::External,
    ];
}

/// The compiled `compliance` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Compliance {
    on: bool,
    internal: bool,
    external: bool,
    disabled: u8,
    read_metadata_only: bool,
    read: Vec<(String, Vec<String>)>,
    read_ignore: Vec<String>,
    write_metadata_only: bool,
    write: Vec<String>,
    write_ignore: Vec<String>,
}

/// Whether `pattern` (`*` any run, `?` one byte of a character) matches `text`.
#[must_use]
// ARITH: indices into the two byte strings, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some(b'*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == b'?' || c == t[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    while p.get(pi) == Some(&b'*') {
        pi += 1;
    }
    pi == p.len()
}

fn any(patterns: &[String], text: &str) -> bool {
    patterns.iter().any(|p| glob(p, text))
}

fn strings(section: &Json, key: &str) -> Vec<String> {
    match section.get(key) {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|i| match i {
                Json::Str(s) => Some(s.clone()),
                _ => None,
            })
            // ALLOC: at most MAX_WATCHED names, once a configuration load.
            .collect(),
        // ALLOC: empty.
        _ => Vec::new(),
    }
}

fn flag(section: &Json, key: &str) -> bool {
    matches!(section.get(key), Some(Json::Bool(true)))
}

/// Whether `pattern` is one of stock's regular expressions, which this server
/// does not match.
fn regex(pattern: &str) -> bool {
    pattern.len() > 1 && pattern.starts_with('/') && pattern.ends_with('/')
}

/// Why a `read_watched_fields` value cannot be held, if it cannot.
pub(super) fn check_watched(value: &Json) -> Result<(), &'static str> {
    let Json::Obj(entries) = value else {
        return Err(
            "[read_watched_fields] is not a valid audit setting: it must map index patterns to lists of field names",
        );
    };
    if entries.len() > MAX_WATCHED {
        return Err(
            "[read_watched_fields] is not a valid audit setting: it holds too many index patterns",
        );
    }
    for (index, fields) in entries {
        let Json::Arr(fields) = fields else {
            return Err(
                "[read_watched_fields] is not a valid audit setting: it must map index patterns to lists of field names",
            );
        };
        if index.is_empty() || index.len() > MAX_PATTERN || fields.len() > MAX_WATCHED {
            return Err(
                "[read_watched_fields] is not a valid audit setting: it holds a pattern or list that is too long",
            );
        }
        for field in fields {
            match field {
                Json::Str(f) if !f.is_empty() && f.len() <= MAX_PATTERN => {}
                _ => {
                    return Err(
                        "[read_watched_fields] is not a valid audit setting: it holds a field that is not a short name",
                    );
                }
            }
        }
    }
    Ok(())
}

impl Compliance {
    /// The configuration of the stored document `doc` (the whole audit
    /// document, `enabled`, `audit` and `compliance`).
    ///
    /// # Errors
    ///
    /// A message naming what this server cannot honour: a regular expression
    /// pattern, or a write diff (`write_log_diffs` with `write_metadata_only`
    /// off), which needs the previous document read on every write.
    pub fn compile(doc: &Json) -> Result<Self, &'static str> {
        // ALLOC: empty, once a configuration load.
        let empty = Json::Obj(Vec::new());
        let section = doc.get("compliance").unwrap_or(&empty);
        let audit = doc.get("audit").unwrap_or(&empty);
        let read: Vec<(String, Vec<String>)> = match section.get("read_watched_fields") {
            Some(Json::Obj(entries)) => entries
                .iter()
                .map(|(index, fields)| {
                    let fields = match fields {
                        Json::Arr(items) => items
                            .iter()
                            .filter_map(|f| match f {
                                Json::Str(s) => Some(s.clone()),
                                _ => None,
                            })
                            // ALLOC: at most MAX_WATCHED names an entry, once a configuration load.
                            .collect(),
                        // ALLOC: empty.
                        _ => Vec::new(),
                    };
                    (index.clone(), fields)
                })
                // ALLOC: at most MAX_WATCHED entries, once a configuration load.
                .collect(),
            // ALLOC: empty.
            _ => Vec::new(),
        };
        let compiled = Self {
            on: flag(doc, "enabled") && flag(section, "enabled"),
            internal: flag(section, "internal_config"),
            external: flag(section, "external_config"),
            disabled: strings(audit, "disabled_categories")
                .iter()
                .filter_map(|c| Kind::ALL.iter().find(|k| k.name() == c))
                .fold(0, |bits, k| bits | k.bit()),
            read_metadata_only: flag(section, "read_metadata_only"),
            read,
            read_ignore: strings(section, "read_ignore_users"),
            write_metadata_only: flag(section, "write_metadata_only"),
            write: strings(section, "write_watched_indices"),
            write_ignore: strings(section, "write_ignore_users"),
        };
        if flag(section, "write_log_diffs") && !compiled.write_metadata_only {
            return Err(
                "[write_log_diffs] needs the previous document read on every write, which this server does not do; set write_metadata_only or turn write_log_diffs off",
            );
        }
        let patterns = compiled
            .read
            .iter()
            .flat_map(|(index, fields)| std::iter::once(index).chain(fields))
            .chain(&compiled.read_ignore)
            .chain(&compiled.write)
            .chain(&compiled.write_ignore);
        for pattern in patterns {
            if regex(pattern) {
                return Err(
                    "regular expression patterns are not supported in compliance settings; use * and ?",
                );
            }
        }
        Ok(compiled)
    }

    /// Whether an event of `kind` for `user` is raised: compliance is on, the
    /// category is not disabled, its own switch is on (internal and external
    /// configuration), and the user is not ignored for reads or writes.
    #[must_use]
    pub fn raises(&self, kind: Kind, user: Option<&str>) -> bool {
        if !self.on || self.disabled & kind.bit() != 0 {
            return false;
        }
        let ignore = match kind {
            Kind::InternalRead if !self.internal => return false,
            Kind::InternalWrite if !self.internal => return false,
            Kind::External => return self.external,
            Kind::DocRead | Kind::InternalRead => &self.read_ignore,
            Kind::DocWrite | Kind::InternalWrite => &self.write_ignore,
        };
        user.is_none_or(|u| !any(ignore, u))
    }

    /// Whether compliance is on at all.
    #[must_use]
    pub fn raises_any(&self) -> bool {
        self.on
    }

    /// Whether reads of `index` are watched at all.
    #[must_use]
    pub fn watches_reads(&self, index: &str) -> bool {
        !index.starts_with(AUDIT_INDEX_PREFIX) && self.read.iter().any(|(p, _)| glob(p, index))
    }

    /// Whether reading `field` (a dotted path) of `index` is on record.
    #[must_use]
    pub fn watches_field(&self, index: &str, field: &str) -> bool {
        !index.starts_with(AUDIT_INDEX_PREFIX)
            && self
                .read
                .iter()
                .any(|(p, fields)| glob(p, index) && any(fields, field))
    }

    /// Whether writes to `index` are on record.
    #[must_use]
    pub fn watches_writes(&self, index: &str) -> bool {
        !index.starts_with(AUDIT_INDEX_PREFIX) && any(&self.write, index)
    }

    /// Whether a read event names the fields only, not their values.
    #[must_use]
    pub fn read_metadata_only(&self) -> bool {
        self.read_metadata_only
    }

    /// Whether a write event leaves out the document.
    #[must_use]
    pub fn write_metadata_only(&self) -> bool {
        self.write_metadata_only
    }
}
