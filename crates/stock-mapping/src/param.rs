//! `ParametrizedFieldMapper.Parameter`: one mapping parameter of a field
//! type, with its default, its parse, whether and how it may change in a
//! merge, when it is written and how a conflict names its value.

use oss_doc::mapping::json::{Json, java_float};

use crate::ctx::IndexContext;
use crate::error::Result;
use crate::write::Out;

/// A parameter's value, as Java holds it.
#[derive(Clone, Debug)]
pub(crate) enum Val {
    /// A `Boolean`.
    Bool(bool),
    /// An `Explicit<Boolean>`: the value, and whether it was given.
    Explicit(bool, bool),
    /// An `Integer`.
    Int(i32),
    /// A `Float`.
    Float(f32),
    /// A `String`, or `null`.
    Str(Option<String>),
    /// A `List<String>`.
    Strs(Vec<String>),
    /// A field's `meta`: a `TreeMap<String, String>`, sorted.
    Meta(Vec<(String, String)>),
    /// A number `null_value`: Java's `toString` of the parsed number, or
    /// `null`. The JSON it writes is the same text.
    Number(Option<String>),
}

impl PartialEq for Val {
    /// `Objects.equals`: `Float` by its bits.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Explicit(a, x), Self::Explicit(b, y)) => a == b && x == y,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Str(a), Self::Str(b)) | (Self::Number(a), Self::Number(b)) => a == b,
            (Self::Strs(a), Self::Strs(b)) => a == b,
            (Self::Meta(a), Self::Meta(b)) => a == b,
            _ => false,
        }
    }
}

impl Val {
    /// The boolean a `Bool` or `Explicit` holds.
    pub(crate) fn flag(&self) -> bool {
        match self {
            Self::Bool(b) | Self::Explicit(b, _) => *b,
            _ => false,
        }
    }

    /// The string a `Str` holds.
    pub(crate) fn str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => s.as_deref(),
            _ => None,
        }
    }

    /// The integer an `Int` holds.
    pub(crate) fn int(&self) -> i32 {
        match self {
            Self::Int(i) => *i,
            _ => 0,
        }
    }

    /// `Objects.toString`, as a conflict prints a value.
    pub(crate) fn java_string(&self) -> String {
        match self {
            // ALLOC: a conflict or written value; one short string.
            Self::Bool(b) | Self::Explicit(b, _) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => java_float(*f),
            Self::Str(s) | Self::Number(s) => s.clone().unwrap_or_else(|| "null".into()),
            // ALLOC: error path; a conflict message.
            Self::Strs(items) => format!("[{}]", items.join(", ")),
            Self::Meta(entries) => {
                let inner: Vec<String> = entries.iter().map(|(k, v)| format!("{k}={v}")).collect();
                // ALLOC: error path; a conflict message.
                format!("{{{}}}", inner.join(", "))
            }
        }
    }

    /// `XContentBuilder.field(name, value)`.
    pub(crate) fn write(&self, name: &str, out: &mut Out) {
        out.key(name);
        match self {
            Self::Bool(b) | Self::Explicit(b, _) => out.bool(*b),
            // ALLOC: one integer's digits.
            Self::Int(i) => out.raw(&i.to_string()),
            Self::Float(f) => out.raw(&java_float(*f)),
            Self::Str(None) | Self::Number(None) => out.raw("null"),
            Self::Str(Some(s)) => out.string(s),
            Self::Number(Some(n)) => out.raw(n),
            Self::Strs(items) => {
                out.begin_array();
                for item in items {
                    out.string(item);
                }
                out.end_array();
            }
            Self::Meta(entries) => {
                out.begin_object();
                for (k, v) in entries {
                    out.key(k);
                    out.string(v);
                }
                out.end_object();
            }
        }
    }
}

/// When a parameter is written (`setSerializerCheck`).
#[derive(Clone, Copy)]
pub(crate) enum Check {
    /// When configured: set to a value other than its default.
    Configured,
    /// Java's own check over whether it is configured, its value and the
    /// field's values.
    Custom(fn(bool, &Val, &[Val]) -> bool),
}

/// A parameter's definition.
#[derive(Clone, Copy)]
pub(crate) struct Param {
    /// Its name in a mapping.
    pub name: &'static str,
    /// Whether a merge may change it.
    pub updateable: bool,
    /// Whether `null` is a value it takes.
    pub accepts_null: bool,
    /// Its default, from the index and the values before it.
    pub default: fn(&IndexContext, &[Val]) -> Val,
    /// Reads a given value; the first argument is the field's name.
    pub parse: fn(&IndexContext, &str, &Json) -> Result<Val>,
    /// When it is written.
    pub check: Check,
    /// Java's merge validator over the current and merged values, when it
    /// is not the default (updateable, or unchanged).
    pub merge_ok: Option<fn(&Val, &Val) -> bool>,
    /// Java's merge value normalizer over the current and incoming values.
    pub normalize: Option<fn(&Val, &Val) -> Val>,
    /// Java's validator, run after a parse and after a merge.
    pub validate: Option<fn(&IndexContext, &Val) -> Result<()>>,
    /// How a conflict prints a value (`conflictSerializer`), when not
    /// `Objects.toString`.
    pub conflict: Option<fn(&Val) -> String>,
    /// How it is written, when not `XContentBuilder.field`.
    pub write: Option<fn(&str, &Val, &mut Out)>,
}

impl Param {
    /// A parameter that takes nothing special: not updateable, no `null`,
    /// written when configured.
    pub(crate) const fn new(
        name: &'static str,
        default: fn(&IndexContext, &[Val]) -> Val,
        parse: fn(&IndexContext, &str, &Json) -> Result<Val>,
    ) -> Self {
        Self {
            name,
            updateable: false,
            accepts_null: false,
            default,
            parse,
            check: Check::Configured,
            merge_ok: None,
            normalize: None,
            validate: None,
            conflict: None,
            write: None,
        }
    }

    /// The same, updateable.
    pub(crate) const fn updateable(mut self) -> Self {
        self.updateable = true;
        self
    }

    /// The same, taking `null`.
    pub(crate) const fn nullable(mut self) -> Self {
        self.accepts_null = true;
        self
    }

    /// The same with the check `check`.
    pub(crate) const fn checked(mut self, check: Check) -> Self {
        self.check = check;
        self
    }

    /// The same with Java's merge validator.
    pub(crate) const fn merging(mut self, ok: fn(&Val, &Val) -> bool) -> Self {
        self.merge_ok = Some(ok);
        self
    }

    /// The same with Java's validator.
    pub(crate) const fn validated(mut self, v: fn(&IndexContext, &Val) -> Result<()>) -> Self {
        self.validate = Some(v);
        self
    }

    /// Whether a merge from `current` to `merged` is allowed.
    pub(crate) fn may_merge(&self, current: &Val, merged: &Val) -> bool {
        match self.merge_ok {
            Some(ok) => ok(current, merged),
            None => self.updateable || current == merged,
        }
    }

    /// How a conflict prints `v`.
    pub(crate) fn conflict_text(&self, v: &Val) -> String {
        match self.conflict {
            Some(f) => f(v),
            None => v.java_string(),
        }
    }

    /// Writes `v` when the check says so; `values` are the field's.
    pub(crate) fn write_if(&self, ctx: &IndexContext, at: usize, values: &[Val], out: &mut Out) {
        let v = &values[at];
        let configured = *v != (self.default)(ctx, &values[..at]);
        let write = match self.check {
            Check::Configured => configured,
            Check::Custom(f) => f(configured, v, values),
        };
        if write {
            match self.write {
                Some(w) => w(self.name, v, out),
                None => v.write(self.name, out),
            }
        }
    }
}

/// `Parameter.boolParam`'s read.
pub(crate) fn parse_bool(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    crate::node::boolean(n).map(Val::Bool)
}

/// `Parameter.explicitBoolParam`'s read.
pub(crate) fn parse_explicit(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    crate::node::boolean(n).map(|b| Val::Explicit(b, true))
}

/// `Parameter.intParam`'s read.
pub(crate) fn parse_int(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    crate::node::integer(n).map(Val::Int)
}

/// `Parameter.floatParam`'s read.
pub(crate) fn parse_float(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    crate::node::float(n).map(Val::Float)
}

/// `Parameter.stringParam`'s read: `nodeStringValue`, `null` as `null`.
pub(crate) fn parse_str(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    Ok(Val::Str(match n {
        Json::Null => None,
        other => Some(crate::node::text(other)),
    }))
}

/// `TypeParsers.parseMeta`: an object of at most 100 string entries, keys
/// up to 255 and values up to 10,000 code points, kept sorted by key.
pub(crate) fn parse_meta(_: &IndexContext, name: &str, n: &Json) -> Result<Val> {
    use crate::error::Failure;
    let Some(members) = crate::node::members(n) else {
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!(
            "[meta] must be an object, got {}[{}] for field [{name}]",
            crate::node::class_name(n),
            crate::node::text(n)
        )));
    };
    if members.len() > 100 {
        // ALLOC: error path; one message.
        return Err(Failure::parsing(format!(
            "[meta] can't have more than 100 entries, but got {} on field [{name}]",
            members.len()
        )));
    }
    // ALLOC: the entries, at most 100 bounded strings.
    let mut sorted = Vec::with_capacity(members.len());
    for (k, v) in members {
        if k.chars().count() > 255 {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "[meta] keys can't be longer than 255 chars, but got [{k}] for field [{name}]"
            )));
        }
        match v {
            Json::Null => {
                // ALLOC: error path; one message.
                return Err(Failure::parsing(format!(
                    "[meta] values can't be null (field [{name}])"
                )));
            }
            Json::Str(s) if s.chars().count() > 10_000 => {
                // ALLOC: error path; one message.
                return Err(Failure::parsing(format!(
                    "[meta] values can't be longer than 10000 chars, but got [{s}] for field [{name}]"
                )));
            }
            Json::Str(s) => sorted.push((k.clone(), s.clone())),
            other => {
                // ALLOC: error path; one message.
                return Err(Failure::parsing(format!(
                    "[meta] values can only be strings, but got {}[{}] for field [{name}]",
                    crate::node::class_name(other),
                    crate::node::text(other)
                )));
            }
        }
    }
    sorted.sort_by(|a, b| oss_doc::mapping::json::java_cmp(&a.0, &b.0));
    Ok(Val::Meta(sorted))
}

/// `Parameter.metaParam()`: updateable, empty by default.
pub(crate) const META: Param =
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    Param::new("meta", |_, _| Val::Meta(Vec::new()), parse_meta).updateable();

/// `Parameter.boostParam()`: updateable, 1.0.
pub(crate) const BOOST: Param =
    Param::new("boost", |_, _| Val::Float(1.0), parse_float).updateable();

/// `Parameter.indexParam`, true by default.
pub(crate) const INDEX: Param = Param::new("index", |_, _| Val::Bool(true), parse_bool);

/// `Parameter.storeParam`, false by default.
pub(crate) const STORE: Param = Param::new("store", |_, _| Val::Bool(false), parse_bool);

/// `Parameter.docValuesParam`, true by default.
pub(crate) const DOC_VALUES: Param = Param::new("doc_values", |_, _| Val::Bool(true), parse_bool);

/// `explicitBoolParam` written as its value, a conflict printing the value.
pub(crate) const fn explicit(
    name: &'static str,
    default: fn(&IndexContext, &[Val]) -> Val,
) -> Param {
    let mut p = Param::new(name, default, parse_explicit).updateable();
    // ALLOC: error path; a conflict message.
    p.conflict = Some(|v| v.flag().to_string());
    p
}

/// `Parameter.restrictedStringParam`'s validator message.
pub(crate) fn restricted(v: &Val, name: &str, accepted: &[&str]) -> Result<()> {
    let s = v.str().unwrap_or("null");
    if accepted.contains(&s) {
        return Ok(());
    }
    // ALLOC: error path; one message.
    Err(crate::error::Failure::parsing(format!(
        "Unknown value [{s}] for field [{name}] - accepted values are [{}]",
        accepted.join(", ")
    )))
}

#[cfg(test)]
#[path = "param_tests.rs"]
mod tests;
