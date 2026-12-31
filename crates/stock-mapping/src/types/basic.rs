//! `BooleanFieldMapper`, `BinaryFieldMapper` and `IpFieldMapper`.

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::Result;
use crate::field::TypeDef;
use crate::param::{BOOST, DOC_VALUES, INDEX, META, Param, STORE, Val, explicit, parse_str};

/// `ignore_malformed`, defaulting to `index.mapping.ignore_malformed`.
pub(crate) const IGNORE_MALFORMED: Param = explicit("ignore_malformed", |c, _| {
    Val::Explicit(c.ignore_malformed, false)
});

/// A `null_value` read as `nodeBooleanValue`, `null` as `null`.
fn parse_bool_or_null(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    Ok(Val::Number(match n {
        Json::Null => None,
        // ALLOC: one boolean's text.
        other => Some(crate::node::boolean(other)?.to_string()),
    }))
}

/// A `null_value` string, `null` by default.
pub(crate) const NULL_STRING: Param =
    Param::new("null_value", |_, _| Val::Str(None), parse_str).nullable();

const BOOLEAN_PARAMS: &[Param] = &[
    META,
    BOOST,
    DOC_VALUES,
    INDEX,
    Param::new("null_value", |_, _| Val::Number(None), parse_bool_or_null).nullable(),
    STORE,
];

/// `boolean`.
pub(crate) static BOOLEAN: TypeDef = TypeDef {
    name: "boolean",
    params: BOOLEAN_PARAMS,
    order: None,
    build: None,
    extra_fields: super::none,
};

const BINARY_PARAMS: &[Param] = &[
    META,
    STORE,
    Param::new(
        "doc_values",
        |_, _| Val::Bool(false),
        crate::param::parse_bool,
    ),
];

/// `binary`.
pub(crate) static BINARY: TypeDef = TypeDef {
    name: "binary",
    params: BINARY_PARAMS,
    order: None,
    build: None,
    extra_fields: super::none,
};

const IP_PARAMS: &[Param] = &[
    INDEX,
    DOC_VALUES,
    STORE,
    IGNORE_MALFORMED,
    NULL_STRING,
    META,
];

/// `ip`.
pub(crate) static IP: TypeDef = TypeDef {
    name: "ip",
    params: IP_PARAMS,
    order: None,
    build: None,
    extra_fields: super::none,
};
