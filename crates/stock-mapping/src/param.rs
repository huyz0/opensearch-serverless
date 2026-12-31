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
            Self::Bool(b) | Self::Explicit(b, _) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => java_float(*f),
            Self::Str(s) | Self::Number(s) => s.clone().unwrap_or_else(|| "null".into()),
            Self::Strs(items) => format!("[{}]", items.join(", ")),
            Self::Meta(entries) => {
                let inner: Vec<String> = entries.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!("{{{}}}", inner.join(", "))
            }
        }
    }

    /// `XContentBuilder.field(name, value)`.
    pub(crate) fn write(&self, name: &str, out: &mut Out) {
        out.key(name);
        match self {
            Self::Bool(b) | Self::Explicit(b, _) => out.bool(*b),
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
        return Err(Failure::parsing(format!(
            "[meta] must be an object, got {}[{}] for field [{name}]",
            crate::node::class_name(n),
            crate::node::text(n)
        )));
    };
    if members.len() > 100 {
        return Err(Failure::parsing(format!(
            "[meta] can't have more than 100 entries, but got {} on field [{name}]",
            members.len()
        )));
    }
    // ALLOC: the entries, at most 100 bounded strings.
    let mut sorted = Vec::with_capacity(members.len());
    for (k, v) in members {
        if k.chars().count() > 255 {
            return Err(Failure::parsing(format!(
                "[meta] keys can't be longer than 255 chars, but got [{k}] for field [{name}]"
            )));
        }
        match v {
            Json::Null => {
                return Err(Failure::parsing(format!(
                    "[meta] values can't be null (field [{name}])"
                )));
            }
            Json::Str(s) if s.chars().count() > 10_000 => {
                return Err(Failure::parsing(format!(
                    "[meta] values can't be longer than 10000 chars, but got [{s}] for field [{name}]"
                )));
            }
            Json::Str(s) => sorted.push((k.clone(), s.clone())),
            other => {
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
    p.conflict = Some(|v| v.flag().to_string());
    p
}

/// `Parameter.restrictedStringParam`'s validator message.
pub(crate) fn restricted(v: &Val, name: &str, accepted: &[&str]) -> Result<()> {
    let s = v.str().unwrap_or("null");
    if accepted.contains(&s) {
        return Ok(());
    }
    Err(crate::error::Failure::parsing(format!(
        "Unknown value [{s}] for field [{name}] - accepted values are [{}]",
        accepted.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_doc::mapping::json::parse;

    fn ctx() -> IndexContext {
        IndexContext::from_settings("i", std::iter::empty()).unwrap()
    }

    #[test]
    fn values_print_as_java_objects_do() {
        assert_eq!(Val::Float(1.0).java_string(), "1.0");
        assert_eq!(Val::Str(None).java_string(), "null");
        assert_eq!(
            Val::Strs(vec!["a".into(), "b".into()]).java_string(),
            "[a, b]"
        );
        assert_eq!(
            Val::Meta(vec![("a".into(), "1".into()), ("b".into(), "2".into())]).java_string(),
            "{a=1, b=2}"
        );
        assert_eq!(Val::Number(Some("5".into())).java_string(), "5");
        assert_eq!(Val::Explicit(true, false).java_string(), "true");
        assert_eq!(Val::Int(3).java_string(), "3");
    }

    #[test]
    fn floats_compare_by_bits_and_kinds_never_match() {
        assert_eq!(Val::Float(f32::NAN), Val::Float(f32::NAN));
        assert_ne!(Val::Float(0.0), Val::Float(-0.0));
        assert_ne!(Val::Bool(true), Val::Explicit(true, true));
        assert_ne!(Val::Explicit(true, false), Val::Explicit(true, true));
        assert!(Val::Bool(true).flag());
        assert!(!Val::Int(1).flag());
        assert_eq!(Val::Bool(true).str(), None);
        assert_eq!(Val::Bool(true).int(), 0);
    }

    #[test]
    fn values_write_as_xcontent_fields() {
        let mut out = Out::new();
        out.begin_object();
        Val::Float(2.0).write("f", &mut out);
        Val::Str(None).write("s", &mut out);
        Val::Number(Some("7".into())).write("n", &mut out);
        Val::Strs(vec!["x".into()]).write("l", &mut out);
        Val::Meta(vec![("k".into(), "v".into())]).write("m", &mut out);
        out.end_object();
        assert_eq!(
            out.finish(),
            r#"{"f":2.0,"s":null,"n":7,"l":["x"],"m":{"k":"v"}}"#
        );
    }

    #[test]
    fn meta_is_checked_and_sorted() {
        let c = ctx();
        let Val::Meta(m) = parse_meta(&c, "f", &parse(br#"{"b":"2","a":"1"}"#).unwrap()).unwrap()
        else {
            panic!()
        };
        assert_eq!(m, vec![("a".into(), "1".into()), ("b".into(), "2".into())]);
        let e = parse_meta(&c, "f", &parse(b"5").unwrap()).unwrap_err();
        assert_eq!(
            e.message,
            "[meta] must be an object, got Integer[5] for field [f]"
        );
        let e = parse_meta(&c, "f", &parse(br#"{"a":null}"#).unwrap()).unwrap_err();
        assert_eq!(e.message, "[meta] values can't be null (field [f])");
        let e = parse_meta(&c, "f", &parse(br#"{"a":1}"#).unwrap()).unwrap_err();
        assert_eq!(
            e.message,
            "[meta] values can only be strings, but got Integer[1] for field [f]"
        );
        let long_key = format!(r#"{{"{}":"v"}}"#, "k".repeat(256));
        assert!(parse_meta(&c, "f", &parse(long_key.as_bytes()).unwrap()).is_err());
        let long_value = format!(r#"{{"k":"{}"}}"#, "v".repeat(10_001));
        assert!(parse_meta(&c, "f", &parse(long_value.as_bytes()).unwrap()).is_err());
        let many: Vec<String> = (0..101).map(|i| format!(r#""k{i}":"v""#)).collect();
        let many = format!("{{{}}}", many.join(","));
        assert!(parse_meta(&c, "f", &parse(many.as_bytes()).unwrap()).is_err());
    }

    #[test]
    fn restricted_strings_name_the_accepted_values() {
        assert!(
            restricted(
                &Val::Str(Some("docs".into())),
                "index_options",
                &["docs", "freqs"]
            )
            .is_ok()
        );
        let e = restricted(
            &Val::Str(Some("x".into())),
            "index_options",
            &["docs", "freqs"],
        )
        .unwrap_err();
        assert_eq!(
            e.message,
            "Unknown value [x] for field [index_options] - accepted values are [docs, freqs]"
        );
    }

    #[test]
    fn a_parameter_is_written_when_its_check_says_so() {
        let c = ctx();
        let values = [Val::Bool(false), Val::Bool(true)];
        let mut out = Out::new();
        out.begin_object();
        INDEX.write_if(&c, 0, &values, &mut out);
        INDEX.write_if(&c, 1, &values, &mut out);
        Param::new("always", |_, _| Val::Bool(false), parse_bool)
            .checked(Check::Custom(|_, _, _| true))
            .write_if(&c, 0, &values, &mut out);
        out.end_object();
        assert_eq!(out.finish(), r#"{"index":false,"always":false}"#);
        assert!(INDEX.may_merge(&Val::Bool(true), &Val::Bool(true)));
        assert!(!INDEX.may_merge(&Val::Bool(true), &Val::Bool(false)));
        assert!(META.may_merge(
            &Val::Meta(vec![]),
            &Val::Meta(vec![("a".into(), "b".into())])
        ));
        assert_eq!(
            explicit("x", |_, _| Val::Explicit(false, false))
                .conflict_text(&Val::Explicit(true, true)),
            "true"
        );
    }
}
