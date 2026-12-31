//! `TextFieldMapper`, with `TextParams`' analyzers.

use oss_doc::mapping::json::Json;

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::field::{Slot, TypeDef};
use crate::param::{
    BOOST, Check, INDEX, META, Param, STORE, Val, parse_bool, parse_int, parse_str, restricted,
};
use crate::types::keyword::{SIMILARITY, norms};

/// `analyzerParam`'s read: an analyzer of the index. A name this port does
/// not know is refused rather than reported missing: a plugin may provide it.
fn parse_analyzer(ctx: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    let name = crate::node::text(n);
    if ctx.has_analyzer(&name) {
        Ok(Val::Str(Some(name)))
    } else {
        Err(Failure::unsupported(format_args!("the analyzer [{name}]")))
    }
}

/// `checkAllowedInMode(INDEX_TIME)`: an analyzer with search-time-only
/// filters is refused (Java's message lists the filters, which this port
/// does not resolve).
fn index_time(ctx: &IndexContext, v: &Val) -> Result<()> {
    match v.str() {
        Some(name) if ctx.search_only(name) => Err(Failure::unsupported(format_args!(
            "the search-time analyzer [{name}] as an index analyzer"
        ))),
        _ => Ok(()),
    }
}

/// `index_prefixes` and `fielddata_frequency_filter`: absent or `null` only.
fn parse_refused(_: &IndexContext, _: &str, n: &Json) -> Result<Val> {
    match n {
        Json::Null => Ok(Val::Str(None)),
        _ => Err(Failure::unsupported(
            "[index_prefixes] or [fielddata_frequency_filter]",
        )),
    }
}

const INDEX_OPTIONS: usize = 2;
const ANALYZER: usize = 5;
const SEARCH_ANALYZER: usize = 6;
const SEARCH_QUOTE_ANALYZER: usize = 7;
const POSITION_INCREMENT_GAP: usize = 9;
const INDEX_PHRASES: usize = 13;

const PARAMS: &[Param] = &[
    INDEX,
    STORE,
    Param::new(
        "index_options",
        |_, _| Val::Str(Some("positions".into())),
        parse_str,
    )
    .validated(|_, v| {
        restricted(
            v,
            "index_options",
            &["positions", "docs", "freqs", "offsets"],
        )
    }),
    norms(true),
    Param::new("term_vector", |_, _| Val::Str(Some("no".into())), parse_str).validated(|_, v| {
        restricted(
            v,
            "term_vector",
            &[
                "no",
                "yes",
                "with_positions",
                "with_offsets",
                "with_positions_offsets",
                "with_positions_payloads",
                "with_positions_offsets_payloads",
            ],
        )
    }),
    Param::new(
        "analyzer",
        |_, _| Val::Str(Some("default".into())),
        parse_analyzer,
    )
    .checked(Check::Custom(|configured, v, all| {
        configured || *v != all[SEARCH_ANALYZER] || *v != all[SEARCH_QUOTE_ANALYZER]
    }))
    .validated(index_time),
    Param::new(
        "search_analyzer",
        |c, before| match c.default_search() {
            Some(name) => Val::Str(Some(name.into())),
            None => before[ANALYZER].clone(),
        },
        parse_analyzer,
    )
    .updateable()
    .checked(Check::Custom(|configured, v, all| {
        configured || *v != all[SEARCH_QUOTE_ANALYZER]
    })),
    Param::new(
        "search_quote_analyzer",
        |c, before| match c.default_search_quoted() {
            Some(name) => Val::Str(Some(name.into())),
            None => before[SEARCH_ANALYZER].clone(),
        },
        parse_analyzer,
    )
    .updateable(),
    SIMILARITY,
    Param::new("position_increment_gap", |_, _| Val::Int(-1), parse_int),
    Param::new("fielddata", |_, _| Val::Bool(false), parse_bool).updateable(),
    Param::new(
        "fielddata_frequency_filter",
        |_, _| Val::Str(None),
        parse_refused,
    )
    .updateable(),
    Param::new("eager_global_ordinals", |_, _| Val::Bool(false), parse_bool).updateable(),
    Param::new("index_phrases", |_, _| Val::Bool(false), parse_bool),
    Param::new("index_prefixes", |_, _| Val::Str(None), parse_refused).nullable(),
    BOOST,
    META,
];

/// `TextFieldMapper.doXContentBody`'s order.
const ORDER: &[Slot] = &[
    Slot::P(15),
    Slot::P(0),
    Slot::P(1),
    Slot::Fields,
    Slot::CopyTo,
    Slot::P(16),
    Slot::P(INDEX_OPTIONS),
    Slot::P(4),
    Slot::P(3),
    Slot::P(ANALYZER),
    Slot::P(SEARCH_ANALYZER),
    Slot::P(SEARCH_QUOTE_ANALYZER),
    Slot::P(8),
    Slot::P(12),
    Slot::P(POSITION_INCREMENT_GAP),
    Slot::P(10),
    Slot::P(11),
    Slot::P(14),
    Slot::P(INDEX_PHRASES),
];

/// Whether the field indexes positions (`IndexOptions` at least
/// `DOCS_AND_FREQS_AND_POSITIONS`).
fn has_positions(values: &[Val]) -> bool {
    values[0].flag() && matches!(values[INDEX_OPTIONS].str(), Some("positions" | "offsets"))
}

/// `build`'s checks: a position gap and phrases need positions.
fn build(_: &IndexContext, name: &str, values: &[Val]) -> Result<()> {
    if values[POSITION_INCREMENT_GAP].int() != -1 && !has_positions(values) {
        // ALLOC: error path; one message.
        return Err(Failure::illegal(format!(
            "Cannot set position_increment_gap on field [{name}] without positions enabled"
        )));
    }
    if values[INDEX_PHRASES].flag() {
        if !values[0].flag() {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "Cannot set index_phrases on unindexed field [{name}]"
            )));
        }
        if !has_positions(values) {
            // ALLOC: error path; one message.
            return Err(Failure::illegal(format!(
                "Cannot set index_phrases on field [{name}] if positions are not enabled"
            )));
        }
    }
    Ok(())
}

/// The phrase field `index_phrases` adds.
fn extra(values: &[Val]) -> &'static [&'static str] {
    if values[INDEX_PHRASES].flag() {
        &["._index_phrase"]
    } else {
        &[]
    }
}

/// `text`.
pub(crate) static TEXT: TypeDef = TypeDef {
    name: "text",
    params: PARAMS,
    order: Some(ORDER),
    build: Some(build),
    extra_fields: extra,
};
