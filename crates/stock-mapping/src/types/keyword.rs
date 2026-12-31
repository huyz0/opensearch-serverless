//! `KeywordFieldMapper`, and the parameters it shares with `text`.

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::TypeDef;
use crate::param::{
    BOOST, Check, DOC_VALUES, INDEX, META, Param, STORE, Val, parse_bool, parse_int, parse_str,
    restricted,
};

/// `TextParams.norms(default)`: updateable from true to false only.
pub(crate) const fn norms(default: bool) -> Param {
    let d: fn(&IndexContext, &[Val]) -> Val = if default {
        |_, _| Val::Bool(true)
    } else {
        |_, _| Val::Bool(false)
    };
    Param::new("norms", d, parse_bool)
        .updateable()
        // Turned off, never on again.
        .merging(|old, new| old == new || old.flag())
}

/// `TypeParsers.resolveSimilarity`: a similarity of the index, or `null`.
fn parse_similarity(ctx: &IndexContext, name: &str, n: &Json) -> Result<Val> {
    match n {
        Json::Null => Ok(Val::Str(None)),
        other => {
            let s = crate::node::text(other);
            if s == "classic" {
                // `SimilarityService.getSimilarity` of the retired default.
                return Err(Failure::illegal(
                    "The [classic] similarity may not be used anymore. Please use the [BM25] \
                     similarity or build a custom [scripted] similarity instead.",
                ));
            }
            if ctx.has_similarity(&s) {
                Ok(Val::Str(Some(s)))
            } else {
                // ALLOC: error path; one message.
                Err(Failure::parsing(format!(
                    "Unknown Similarity type [{s}] for field [{name}]"
                )))
            }
        }
    }
}

/// `TextParams.similarity`: not updateable, `null` by default.
pub(crate) const SIMILARITY: Param =
    Param::new("similarity", |_, _| Val::Str(None), parse_similarity).nullable();

/// `multi_value`: `auto` (absent), `true` (a list) or `false` (a scalar).
fn parse_multi_value(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    Ok(Val::Str(Some(crate::node::boolean(n)?.to_string())))
}

/// `ParametrizedFieldMapper.multiValueParameter()`.
pub(crate) const MULTI_VALUE: Param = {
    let mut p = Param::new("multi_value", |_, _| Val::Str(None), parse_multi_value)
        .updateable()
        .checked(Check::Custom(|_, v, _| v.str().is_some()))
        .merging(|old, new| old.str().is_none() || old == new);
    p.normalize = Some(|current, incoming| match incoming.str() {
        None => current.clone(),
        Some(_) => incoming.clone(),
    });
    // ALLOC: error path; a conflict message.
    p.conflict = Some(|v| v.str().unwrap_or("auto").to_owned());
    p.write = Some(|name, v, out| {
        out.key(name);
        out.bool(v.str() == Some("true"));
    });
    p
};

const PARAMS: &[Param] = &[
    INDEX,
    DOC_VALUES,
    STORE,
    Param::new("null_value", |_, _| Val::Str(None), parse_str).nullable(),
    Param::new("eager_global_ordinals", |_, _| Val::Bool(false), parse_bool).updateable(),
    Param::new("ignore_above", |_, _| Val::Int(i32::MAX), parse_int).updateable(),
    Param::new(
        "index_options",
        |_, _| Val::Str(Some("docs".into())),
        parse_str,
    )
    .validated(|_, v| restricted(v, "index_options", &["docs", "freqs"])),
    norms(false),
    SIMILARITY,
    Param::new("use_similarity", |_, _| Val::Bool(false), parse_bool).updateable(),
    Param::new(
        "normalizer",
        |_, _| Val::Str(Some("default".into())),
        parse_str,
    ),
    Param::new(
        "split_queries_on_whitespace",
        |_, _| Val::Bool(false),
        parse_bool,
    )
    .updateable(),
    BOOST,
    META,
    MULTI_VALUE,
];

/// The position of `normalizer` in [`PARAMS`].
const NORMALIZER: usize = 10;

/// `buildFieldType`: a normalizer other than `default` must be the
/// index's (normalizers come only from the index's settings and the
/// built-in `lowercase`).
fn build(ctx: &IndexContext, name: &str, values: &[Val]) -> Result<()> {
    let normalizer = values[NORMALIZER].str().unwrap_or("default");
    if normalizer == "default" || ctx.has_normalizer(normalizer) {
        return Ok(());
    }
    // ALLOC: error path; one message.
    Err(Failure::parsing(format!(
        "normalizer [{normalizer}] not found for field [{name}]"
    )))
}

/// `keyword`.
pub(crate) static KEYWORD: TypeDef = TypeDef {
    name: "keyword",
    params: PARAMS,
    order: None,
    build: Some(build),
    extra_fields: super::none,
};
