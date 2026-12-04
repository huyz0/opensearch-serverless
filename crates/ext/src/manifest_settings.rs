//! A manifest's `settings` section: the cluster settings a plugin declares
//! under its own `plugins.<id>.` prefix (docs/specs/plugin-settings AC-1).

use crate::descriptor::{DescriptorError, Members, path};
use crate::json::Value;
use crate::manifest::array;

/// The most settings one plugin may declare.
pub const MAX_SETTINGS: usize = 16;
const MAX_KEY_BYTES: usize = 80;
const MAX_DOC_BYTES: usize = 256;
const MAX_CHOICES: usize = 16;
const MAX_CHOICE_BYTES: usize = 40;

/// What a declared setting holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingKind {
    /// `true` or `false`.
    Bool {
        /// The value when unset.
        default: bool,
    },
    /// A whole number within `min..=max` (each at most `i32::MAX`).
    Int {
        /// The value when unset.
        default: i32,
        /// The least value.
        min: i32,
        /// The greatest value.
        max: i32,
    },
    /// One of a fixed list of words.
    Choice {
        /// The value when unset, one of `choices`.
        default: String,
        /// The words it may be.
        choices: Vec<String>,
    },
}

/// One setting a plugin declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSetting {
    key: String,
    kind: SettingKind,
    dynamic: bool,
    doc: String,
}

impl PluginSetting {
    /// The key, `plugins.<plugin id>.<name>`.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Its type, default and bounds.
    pub fn kind(&self) -> &SettingKind {
        &self.kind
    }

    /// Whether a running node delivers a change to it.
    pub fn dynamic(&self) -> bool {
        self.dynamic
    }

    /// What it does, for the operator.
    pub fn doc(&self) -> &str {
        &self.doc
    }
}

pub(crate) fn settings(
    top: &Members,
    plugin: &str,
    events: &[String],
) -> Result<Vec<PluginSetting>, DescriptorError> {
    let Some(items) = array(top, "settings")? else {
        return Ok(Vec::new());
    };
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if !events.iter().any(|e| e == "settings.changed") {
        return Err(DescriptorError::at(
            "settings",
            "needs the settings.changed event",
        ));
    }
    if items.len() > MAX_SETTINGS {
        return Err(DescriptorError::at("settings", "more than 16 settings"));
    }
    let prefix = format!("plugins.{plugin}."); // ALLOC: one manifest, one prefix.
    // ALLOC: one manifest, at most MAX_SETTINGS entries.
    let mut out: Vec<PluginSetting> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let at = format!("settings[{i}]"); // ALLOC: one manifest, a short key per setting.
        let Value::Obj(fields) = item else {
            return Err(DescriptorError::at(&at, "not an object"));
        };
        let one = Members::new(
            &at,
            fields.clone(), // ALLOC: one manifest, at most eight members.
            &[
                "key", "type", "default", "dynamic", "doc", "min", "max", "choices",
            ],
        )?;
        let key = one.string("key")?;
        if !valid_key(&key, &prefix) || out.iter().any(|s| s.key == key) {
            return Err(DescriptorError::at(
                &path(&at, "key"),
                "not a key under the plugin's prefix, or repeated",
            ));
        }
        let kind = kind_of(&one, &at)?;
        let dynamic = match one.get("dynamic") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Err(DescriptorError::at(&path(&at, "dynamic"), "not a boolean"));
            }
        };
        let doc = one.string("doc")?;
        if doc.len() > MAX_DOC_BYTES {
            return Err(DescriptorError::at(&path(&at, "doc"), "too long"));
        }
        out.push(PluginSetting {
            key,
            kind,
            dynamic,
            doc,
        });
    }
    Ok(out)
}

/// `prefix` then lower-case letters, digits, `_` and `.`, at most 80 bytes.
fn valid_key(key: &str, prefix: &str) -> bool {
    key.len() <= MAX_KEY_BYTES
        && key.strip_prefix(prefix).is_some_and(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
        })
}

fn kind_of(one: &Members, at: &str) -> Result<SettingKind, DescriptorError> {
    let bad = |field: &str, why: &'static str| DescriptorError::at(&path(at, field), why);
    match one.string("type")?.as_str() {
        "bool" => match one.require("default")? {
            Value::Bool(default) => Ok(SettingKind::Bool { default: *default }),
            _ => Err(bad("default", "not a boolean")),
        },
        "int" => {
            let limit = u64::from(i32::MAX.unsigned_abs());
            let min = i32::try_from(one.int("min", 0, limit)?).unwrap_or(0);
            let max = i32::try_from(one.int("max", 0, limit)?).unwrap_or(0);
            if min > max {
                return Err(bad("min", "above max"));
            }
            let default = one
                .int("default", 0, limit)
                .ok()
                .and_then(|d| i32::try_from(d).ok())
                .filter(|d| (min..=max).contains(d))
                .ok_or_else(|| bad("default", "not a whole number within min and max"))?;
            Ok(SettingKind::Int { default, min, max })
        }
        "choice" => {
            let Some(Value::Arr(items)) = one.get("choices") else {
                return Err(bad("choices", "missing, or not an array"));
            };
            if items.is_empty() || items.len() > MAX_CHOICES {
                return Err(bad("choices", "needs 1 to 16 words"));
            }
            // ALLOC: one manifest, at most MAX_CHOICES words.
            let mut choices: Vec<String> = Vec::new();
            for item in items {
                match item {
                    Value::Str(w)
                        if (1..=MAX_CHOICE_BYTES).contains(&w.len()) && !choices.contains(w) =>
                    {
                        choices.push(w.clone());
                    }
                    _ => return Err(bad("choices", "not plain words, or repeated")),
                }
            }
            let default = one.string("default")?;
            if !choices.contains(&default) {
                return Err(bad("default", "not one of the choices"));
            }
            Ok(SettingKind::Choice { default, choices })
        }
        _ => Err(bad("type", "not bool, int or choice")),
    }
}
