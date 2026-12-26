//! The full-text and pattern queries of a forwarded search other than
//! `match`: `match_phrase`, `multi_match`, `query_string`,
//! `simple_query_string`, `prefix` and `wildcard`, read from 3.10.0's
//! `StreamInput` constructors.
//!
//! Each is kept as the options its `doXContent` would print, under the same
//! keys, with every option at its default left out, so the node runs what
//! the JSON form of the same query runs, and refuses what that refuses.

use crate::stream::Input;

use super::Refusal;
use super::query::{Value, read_float, value};

/// One option of a [`TextQuery`].
#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    /// A string.
    Str(String),
    /// An integer.
    Int(i32),
    /// A float.
    Float(f32),
    /// A boolean.
    Bool(bool),
    /// A generic value (the text of a `match_phrase` or `multi_match`).
    Value(Value),
    /// Fields with their boosts, in the order Java wrote them.
    Fields(Vec<(String, f32)>),
}

/// A full-text or pattern query: its name, the field it is keyed by (for
/// `match_phrase`, `prefix` and `wildcard`), and its options that are not
/// at their defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct TextQuery {
    /// The query's name, as JSON names it.
    pub kind: &'static str,
    /// The field the query's options sit under, for a field query.
    pub field: Option<String>,
    /// The options, each under its JSON key.
    pub params: Vec<(&'static str, Param)>,
}

/// `MultiMatchQueryBuilder.Type`, by ordinal.
const MULTI_MATCH_TYPES: [&str; 6] = [
    "best_fields",
    "most_fields",
    "cross_fields",
    "phrase",
    "phrase_prefix",
    "bool_prefix",
];

/// Options as they are read: a default is not kept.
struct Params(Vec<(&'static str, Param)>);

impl Params {
    fn str(&mut self, key: &'static str, text: Option<String>) {
        if let Some(text) = text {
            self.0.push((key, Param::Str(text)));
        }
    }

    fn int(&mut self, key: &'static str, n: i32, default: i32) {
        if n != default {
            self.0.push((key, Param::Int(n)));
        }
    }

    fn bool(&mut self, key: &'static str, b: bool, default: bool) {
        if b != default {
            self.0.push((key, Param::Bool(b)));
        }
    }

    fn float(&mut self, key: &'static str, f: Option<f32>) {
        if let Some(f) = f {
            self.0.push((key, Param::Float(f)));
        }
    }

    fn opt_bool(&mut self, key: &'static str, b: Option<bool>) {
        if let Some(b) = b {
            self.0.push((key, Param::Bool(b)));
        }
    }
}

/// `readOptionalBoolean`: 0 false, 1 true, 2 unset.
fn optional_bool(input: &mut Input<'_>, what: &'static str) -> Result<Option<bool>, Refusal> {
    match input.byte(what)? {
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        2 => Ok(None),
        _ => Err(Refusal::Unsupported(
            "an optional boolean other than 0, 1 or 2",
        )),
    }
}

/// `readOptionalFloat`.
fn optional_float(input: &mut Input<'_>, what: &'static str) -> Result<Option<f32>, Refusal> {
    if input.bool(what)? {
        Ok(Some(read_float(input, what)?))
    } else {
        Ok(None)
    }
}

/// `Operator.readFromStream`: `or` (the default) or `and`.
fn operator(input: &mut Input<'_>) -> Result<Option<String>, Refusal> {
    match input.vint("operator")? {
        0 => Ok(None),
        // ALLOC: one short word a query.
        1 => Ok(Some("and".to_owned())),
        _ => Err(Refusal::Unsupported("an operator other than or and and")),
    }
}

/// `ZeroTermsQuery.readFromStream`: `none` (the default), `all` or `null`.
fn zero_terms(input: &mut Input<'_>) -> Result<Option<String>, Refusal> {
    match input.vint("zero_terms_query")? {
        0 => Ok(None),
        // ALLOC: one short word a query.
        1 => Ok(Some("all".to_owned())),
        // ALLOC: one short word a query.
        2 => Ok(Some("null".to_owned())),
        _ => Err(Refusal::Unsupported(
            "a zero_terms_query other than none, all or null",
        )),
    }
}

/// `new Fuzziness(in)`: its text; a custom `AUTO:low,high` is refused.
fn fuzziness(input: &mut Input<'_>) -> Result<String, Refusal> {
    let text = input.string("fuzziness")?;
    if input.bool("fuzziness bounds")? {
        return Err(Refusal::Unsupported("fuzziness AUTO with distances"));
    }
    Ok(text)
}

/// `count` fields with their boosts, as `fields` writes them (`readString`
/// and `readFloat` each).
fn fields(input: &mut Input<'_>, count: usize) -> Result<Vec<(String, f32)>, Refusal> {
    // ALLOC: at most the bytes left, checked by the caller's count.
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let field = input.string("a field")?;
        out.push((field, read_float(input, "a field boost")?));
    }
    Ok(out)
}

/// `MatchPhraseQueryBuilder(StreamInput)` after the boost and name.
fn match_phrase(input: &mut Input<'_>) -> Result<TextQuery, Refusal> {
    let field = input.string("a field")?;
    // ALLOC: a handful of options a query.
    let mut p = Params(vec![("query", Param::Value(value(input)?))]);
    p.int("slop", input.vint("slop")?, 0);
    p.str("zero_terms_query", zero_terms(input)?);
    p.str("analyzer", input.optional_string("analyzer")?);
    Ok(TextQuery {
        kind: "match_phrase",
        field: Some(field),
        params: p.0,
    })
}

/// `MultiMatchQueryBuilder(StreamInput)` after the boost and name.
fn multi_match(input: &mut Input<'_>) -> Result<TextQuery, Refusal> {
    // ALLOC: a handful of options a query.
    let mut p = Params(vec![("query", Param::Value(value(input)?))]);
    let count = input.count(5, "multi_match fields")?;
    p.0.push(("fields", Param::Fields(fields(input, count)?)));
    let kind = usize::try_from(input.vint("multi_match type")?)
        .ok()
        .and_then(|i| MULTI_MATCH_TYPES.get(i))
        .ok_or(Refusal::Unsupported("a multi_match type out of range"))?;
    if *kind != "best_fields" {
        // ALLOC: one short word a query.
        p.0.push(("type", Param::Str((*kind).to_owned())));
    }
    p.str("operator", operator(input)?);
    p.str("analyzer", input.optional_string("analyzer")?);
    p.int("slop", input.vint("slop")?, 0);
    if input.bool("fuzziness")? {
        p.str("fuzziness", Some(fuzziness(input)?));
    }
    p.int("prefix_length", input.vint("prefix_length")?, 0);
    p.int("max_expansions", input.vint("max_expansions")?, 50);
    p.str(
        "minimum_should_match",
        input.optional_string("minimum_should_match")?,
    );
    p.str("fuzzy_rewrite", input.optional_string("fuzzy_rewrite")?);
    p.float("tie_breaker", optional_float(input, "tie_breaker")?);
    p.opt_bool("lenient", optional_bool(input, "lenient")?);
    p.float(
        "cutoff_frequency",
        optional_float(input, "cutoff_frequency")?,
    );
    p.str("zero_terms_query", zero_terms(input)?);
    p.bool(
        "auto_generate_synonyms_phrase_query",
        input.bool("auto_generate_synonyms_phrase_query")?,
        true,
    );
    p.bool(
        "fuzzy_transpositions",
        input.bool("fuzzy_transpositions")?,
        true,
    );
    Ok(TextQuery {
        kind: "multi_match",
        field: None,
        params: p.0,
    })
}

/// `QueryStringQueryBuilder(StreamInput)` after the boost and name.
fn query_string(input: &mut Input<'_>) -> Result<TextQuery, Refusal> {
    // ALLOC: a handful of options a query.
    let mut p = Params(vec![("query", Param::Str(input.string("query")?))]);
    p.str("default_field", input.optional_string("default_field")?);
    let count = input.count(5, "query_string fields")?;
    let listed = fields(input, count)?;
    if !listed.is_empty() {
        p.0.push(("fields", Param::Fields(listed)));
    }
    p.str("default_operator", operator(input)?);
    p.str("analyzer", input.optional_string("analyzer")?);
    p.str("quote_analyzer", input.optional_string("quote_analyzer")?);
    p.str(
        "quote_field_suffix",
        input.optional_string("quote_field_suffix")?,
    );
    p.opt_bool(
        "allow_leading_wildcard",
        optional_bool(input, "allow_leading_wildcard")?,
    );
    p.opt_bool(
        "analyze_wildcard",
        optional_bool(input, "analyze_wildcard")?,
    );
    p.bool(
        "enable_position_increments",
        input.bool("enable_position_increments")?,
        true,
    );
    let fuzzy = fuzziness(input)?;
    if fuzzy != "AUTO" {
        p.0.push(("fuzziness", Param::Str(fuzzy)));
    }
    p.int("fuzzy_prefix_length", input.vint("fuzzy_prefix_length")?, 0);
    p.int(
        "fuzzy_max_expansions",
        input.vint("fuzzy_max_expansions")?,
        50,
    );
    p.str("fuzzy_rewrite", input.optional_string("fuzzy_rewrite")?);
    p.int("phrase_slop", input.vint("phrase_slop")?, 0);
    let kind = usize::try_from(input.vint("query_string type")?)
        .ok()
        .and_then(|i| MULTI_MATCH_TYPES.get(i))
        .ok_or(Refusal::Unsupported("a query_string type out of range"))?;
    if *kind != "best_fields" {
        // ALLOC: one short word a query.
        p.0.push(("type", Param::Str((*kind).to_owned())));
    }
    p.float("tie_breaker", optional_float(input, "tie_breaker")?);
    p.str("rewrite", input.optional_string("rewrite")?);
    p.str(
        "minimum_should_match",
        input.optional_string("minimum_should_match")?,
    );
    p.opt_bool("lenient", optional_bool(input, "lenient")?);
    p.str("time_zone", input.optional_string("time_zone")?);
    p.bool("escape", input.bool("escape")?, false);
    p.int(
        "max_determinized_states",
        input.vint("max_determinized_states")?,
        10_000,
    );
    p.bool(
        "auto_generate_synonyms_phrase_query",
        input.bool("auto_generate_synonyms_phrase_query")?,
        true,
    );
    p.bool(
        "fuzzy_transpositions",
        input.bool("fuzzy_transpositions")?,
        true,
    );
    Ok(TextQuery {
        kind: "query_string",
        field: None,
        params: p.0,
    })
}

/// `SimpleQueryStringBuilder(StreamInput)` after the boost and name.
fn simple_query_string(input: &mut Input<'_>) -> Result<TextQuery, Refusal> {
    // ALLOC: a handful of options a query.
    let mut p = Params(vec![("query", Param::Str(input.string("query")?))]);
    // An int, not a vint: its count is checked against the bytes left.
    let count = usize::try_from(input.int("simple_query_string fields")?)
        .ok()
        .filter(|n| n.saturating_mul(5) <= input.remaining())
        .ok_or(Refusal::Unsupported(
            "a simple_query_string field count out of range",
        ))?;
    let listed = fields(input, count)?;
    if !listed.is_empty() {
        p.0.push(("fields", Param::Fields(listed)));
    }
    p.int("flags", input.int("flags")?, -1);
    p.str("analyzer", input.optional_string("analyzer")?);
    p.str("default_operator", operator(input)?);
    let lenient = input.bool("lenient")?;
    if input.bool("lenient set")? {
        p.0.push(("lenient", Param::Bool(lenient)));
    }
    p.bool("analyze_wildcard", input.bool("analyze_wildcard")?, false);
    p.str(
        "minimum_should_match",
        input.optional_string("minimum_should_match")?,
    );
    p.str(
        "quote_field_suffix",
        input.optional_string("quote_field_suffix")?,
    );
    p.bool(
        "auto_generate_synonyms_phrase_query",
        input.bool("auto_generate_synonyms_phrase_query")?,
        true,
    );
    p.int("fuzzy_prefix_length", input.vint("fuzzy_prefix_length")?, 0);
    p.int(
        "fuzzy_max_expansions",
        input.vint("fuzzy_max_expansions")?,
        50,
    );
    p.bool(
        "fuzzy_transpositions",
        input.bool("fuzzy_transpositions")?,
        true,
    );
    Ok(TextQuery {
        kind: "simple_query_string",
        field: None,
        params: p.0,
    })
}

/// `PrefixQueryBuilder` and `WildcardQueryBuilder(StreamInput)`, which
/// write the same fields, after the boost and name.
fn pattern(input: &mut Input<'_>, kind: &'static str) -> Result<TextQuery, Refusal> {
    let field = input.string("a field")?;
    // ALLOC: a handful of options a query.
    let mut p = Params(vec![("value", Param::Str(input.string("a pattern")?))]);
    p.str("rewrite", input.optional_string("rewrite")?);
    p.bool("case_insensitive", input.bool("case_insensitive")?, false);
    Ok(TextQuery {
        kind,
        field: Some(field),
        params: p.0,
    })
}

/// The query named `name`, when it is one of this module's.
pub(super) fn read(name: &str, input: &mut Input<'_>) -> Option<Result<TextQuery, Refusal>> {
    Some(match name {
        "match_phrase" => match_phrase(input),
        "multi_match" => multi_match(input),
        "query_string" => query_string(input),
        "simple_query_string" => simple_query_string(input),
        "prefix" => pattern(input, "prefix"),
        "wildcard" => pattern(input, "wildcard"),
        _ => return None,
    })
}
