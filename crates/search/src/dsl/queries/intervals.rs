//! `intervals`: documents whose field holds words in a given arrangement --
//! in order, within a gap limit, one arrangement inside or around another.
//!
//! Ported from `IntervalQueryBuilder.fromXContent` and the `match`,
//! `any_of` and `all_of` providers (the term-expanding ones are in
//! [`intervals_terms`](super::intervals_terms)) of `IntervalsSourceProvider` with its
//! `IntervalFilter` (server/src/main/java/org/opensearch/index/query/) at
//! OpenSearch 3.10.0. [`intervals_build`](super::intervals_build) holds
//! their `getSource` and `doToQuery`.

use lucene_search::intervals::builder::IntervalMode;

use super::More;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value, int_value, name_value, suggest};
use crate::failure::Failure;

/// The rules a query may hold, as `IntervalsSourceProvider.fromXContent`
/// lists them in its refusal (`fuzzy` is read but not listed).
const RULES: &str = "[match, any_of, all_of, prefix, wildcard, regexp]";

/// A parsed `intervals` query: the field and its one rule.
#[derive(Clone, Debug, PartialEq)]
pub struct Intervals {
    /// The field the intervals are read from.
    pub field: String,
    /// The rule.
    pub rule: Rule,
}

/// One interval rule.
#[derive(Clone, Debug, PartialEq)]
pub enum Rule {
    /// `match`.
    Match(Box<MatchRule>),
    /// `any_of`: any of the rules, then the filter.
    AnyOf(Vec<Rule>, Option<Box<Filter>>),
    /// `all_of`.
    AllOf(Box<AllOf>),
    /// `prefix`, `wildcard`, `regexp` or `fuzzy`.
    Terms(Box<super::intervals_terms::TermRule>),
}

/// The `match` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchRule {
    /// `query`: the text analysed.
    pub query: String,
    /// `max_gaps`; -1 for no limit.
    pub max_gaps: i32,
    /// `mode`, or `ordered` when given.
    pub mode: IntervalMode,
    /// `analyzer`.
    pub analyzer: Option<String>,
    /// `filter`.
    pub filter: Option<Box<Filter>>,
    /// `use_field`.
    pub use_field: Option<String>,
}

/// The `all_of` rule.
#[derive(Clone, Debug, PartialEq)]
pub struct AllOf {
    /// `intervals`.
    pub rules: Vec<Rule>,
    /// `mode`, or `ordered` when given.
    pub mode: IntervalMode,
    /// `max_gaps`; -1 for no limit.
    pub max_gaps: i32,
    /// `filter`.
    pub filter: Option<Box<Filter>>,
}

/// An `IntervalFilter`: a type, lower-cased, and the rule it applies.
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    /// `containing`, `before`, ...; an unknown one is refused when built.
    pub kind: String,
    /// The filtering rule.
    pub rule: Rule,
}

fn parsing(p: &Parser<'_>, reason: String) -> DslError {
    DslError::parsing(p.location(), reason)
}

fn token_name(k: Option<Kind>) -> &'static str {
    k.map_or("null", Kind::name)
}

/// `Expected [<want>] but got [<token>]`.
fn expected(p: &Parser<'_>, want: &str, got: Option<Kind>) -> DslError {
    // ALLOC: error path; one message.
    parsing(
        p,
        format!("Expected [{want}] but got [{}]", token_name(got)),
    )
}

/// `[<rule>] failed to parse field [<name>]`, caused by `cause`.
pub(super) fn failed(p: &Parser<'_>, rule: &str, name: &str, cause: DslError) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!("[{rule}] failed to parse field [{name}]"),
        Some(cause),
    )
}

pub(super) fn type_error(p: &Parser<'_>, rule: &str, name: &str, kind: Option<Kind>) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[{rule}] {name} doesn't support values of type: {}",
            token_name(kind)
        ),
        None,
    )
}

pub(super) fn unknown(p: &Parser<'_>, rule: &str, name: &str, declared: &[&str]) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!("[{rule}] unknown field [{name}]{}", suggest(name, declared)),
        None,
    )
}

/// `ObjectParser.parse` from the rule's name: the next token opens it.
pub(super) fn start_object(p: &mut Parser<'_>, rule: &str) -> Result<(), DslError> {
    let kind = p.next_token();
    if kind == Some(Kind::StartObject) {
        return Ok(());
    }
    Err(DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[{rule}] Expected START_OBJECT but was: {}",
            token_name(kind)
        ),
        None,
    ))
}

/// `IntervalQueryBuilder.fromXContent`: the parser is on the query
/// object's start, and ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let kind = p.next_token();
    if kind != Some(Kind::FieldName) {
        return Err(expected(p, "FIELD_NAME", kind));
    }
    // ALLOC: one name a query.
    let field = p.text().to_owned();
    let kind = p.next_token();
    if kind != Some(Kind::StartObject) {
        return Err(expected(p, "START_OBJECT", kind));
    }
    let mut boost = 1.0;
    let mut rule: Option<(String, Rule)> = None;
    loop {
        let kind = p.next_token();
        match kind {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            other => return Err(expected(p, "FIELD_NAME", other)),
        }
        match p.text() {
            "_name" => {
                p.next_token();
                name_value(p)?;
            }
            "boost" => {
                p.next_token();
                boost = float_value(p)?;
            }
            name => {
                if let Some((first, _)) = &rule {
                    return Err(parsing(
                        p,
                        // ALLOC: error path; one message.
                        format!(
                            "Only one interval rule can be specified, found [{first}] and [{name}]"
                        ),
                    ));
                }
                // ALLOC: one name a query.
                let name = name.to_owned();
                let r = provider(p)?;
                rule = Some((name, r));
            }
        }
    }
    let kind = p.next_token();
    if kind != Some(Kind::EndObject) {
        return Err(expected(p, "END_OBJECT", kind));
    }
    let Some((_, rule)) = rule else {
        return Err(parsing(
            p,
            // ALLOC: error path; one message.
            "Missing intervals from interval query definition".to_owned(),
        ));
    };
    // ALLOC: one box a query.
    Ok(More::Intervals(Box::new(Intervals { field, rule }), boost))
}

/// `IntervalsSourceProvider.fromXContent`: the parser is on the rule's name.
fn provider(p: &mut Parser<'_>) -> Result<Rule, DslError> {
    match p.text() {
        "match" => match_rule(p),
        "any_of" => any_of(p),
        "all_of" => all_of(p),
        name @ ("prefix" | "wildcard" | "regexp" | "fuzzy") => {
            super::intervals_terms::parse(p, name)
        }
        other => Err(parsing(
            p,
            // ALLOC: error path; one message.
            format!("Unknown interval type [{other}], expecting one of {RULES}"),
        )),
    }
}

/// `parseInnerIntervals`: one rule in an object of its own.
fn inner(p: &mut Parser<'_>) -> Result<Rule, DslError> {
    // Rules nest without passing through `parse_inner`.
    crate::dsl::query::check_depth(p)?;
    let kind = p.next_token();
    if kind != Some(Kind::FieldName) {
        return Err(expected(p, "FIELD_NAME", kind));
    }
    let rule = provider(p)?;
    let kind = p.next_token();
    if kind != Some(Kind::EndObject) {
        return Err(expected(p, "END_OBJECT", kind));
    }
    Ok(rule)
}

/// `declareObjectArray`: one object, or an array of them, each a rule.
fn rule_list(p: &mut Parser<'_>, kind: Kind) -> Result<Vec<Rule>, DslError> {
    if kind == Kind::StartObject {
        // ALLOC: one rule.
        return Ok(vec![inner(p)?]);
    }
    // ALLOC: one entry a listed rule, bounded by the body's recording.
    let mut rules = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(rules),
            Some(Kind::StartArray) => {
                return Err(DslError::Failure(Failure::plain(
                    "illegal_state_exception",
                    "expected value but got [START_ARRAY]",
                )));
            }
            Some(_) => rules.push(inner(p)?),
        }
    }
}

/// `IntervalFilter.fromXContent`: the parser is on the filter's object.
fn filter(p: &mut Parser<'_>) -> Result<Box<Filter>, DslError> {
    let kind = p.next_token();
    if kind != Some(Kind::FieldName) {
        return Err(expected(p, "FIELD_NAME", kind));
    }
    if p.text() == "script" {
        return Err(DslError::unsupported("a [script] interval filter"));
    }
    // ALLOC: one type a filter; `IntervalFilter` lower-cases it.
    let kind_name = p.text().to_lowercase();
    let kind = p.next_token();
    if kind != Some(Kind::StartObject) {
        return Err(expected(p, "START_OBJECT", kind));
    }
    let rule = inner(p)?;
    let kind = p.next_token();
    if kind != Some(Kind::EndObject) {
        return Err(expected(p, "END_OBJECT", kind));
    }
    // ALLOC: one box a filter.
    Ok(Box::new(Filter {
        kind: kind_name,
        rule,
    }))
}

/// `IntervalMode.fromString`, case-insensitive.
fn mode_of(text: &str) -> Result<IntervalMode, DslError> {
    match text.to_ascii_lowercase().as_str() {
        "ordered" => Ok(IntervalMode::Ordered),
        "unordered" => Ok(IntervalMode::Unordered),
        "unordered_no_overlap" => Ok(IntervalMode::UnorderedNoOverlap),
        _ => Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("no mode can be parsed from ordinal {text}"),
        )),
    }
}

/// The builder's mode: `ordered` when given, else `mode`, else unordered.
/// A bad `mode` fails the build, which `ConstructingObjectParser` reports
/// as failing after the last required field.
fn build_mode(
    rule: &str,
    ordered: Option<bool>,
    mode: Option<&str>,
) -> Result<IntervalMode, DslError> {
    match (ordered, mode) {
        (Some(true), _) => Ok(IntervalMode::Ordered),
        (Some(false), _) => Ok(IntervalMode::Unordered),
        (None, Some(m)) => mode_of(m).map_err(|cause| {
            DslError::Failure(
                Failure::plain(
                    "x_content_parse_exception",
                    // ALLOC: error path; one message.
                    format!("Failed to build [{rule}] after last required field arrived"),
                )
                .caused_by(cause.into_failure()),
            )
        }),
        (None, None) => Ok(IntervalMode::Unordered),
    }
}

const MATCH_FIELDS: [&str; 7] = [
    "query",
    "max_gaps",
    "ordered",
    "mode",
    "analyzer",
    "filter",
    "use_field",
];

/// `Match.PARSER`: the parser is on the rule's name.
fn match_rule(p: &mut Parser<'_>) -> Result<Rule, DslError> {
    const R: &str = "match";
    start_object(p, R)?;
    let mut query = None;
    let mut max_gaps = -1;
    let mut ordered = None;
    let mut mode: Option<String> = None;
    let mut analyzer = None;
    let mut filter_rule = None;
    let mut use_field = None;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !MATCH_FIELDS.contains(&name) {
            return Err(unknown(p, R, name, &MATCH_FIELDS));
        }
        let kind = p.next_token();
        match (name, kind) {
            // ALLOC: one text a rule.
            ("query", Some(Kind::String)) => query = Some(p.text().to_owned()),
            ("max_gaps", Some(Kind::Number | Kind::String)) => {
                max_gaps = int_value(p).map_err(|e| failed(p, R, name, e))?;
            }
            ("ordered", Some(Kind::Bool | Kind::String)) => {
                ordered = Some(bool_value(p).map_err(|e| failed(p, R, name, e))?);
            }
            // ALLOC: one mode a rule.
            ("mode", Some(Kind::String)) => mode = Some(p.text().to_owned()),
            // ALLOC: one analyzer name a rule.
            ("analyzer", Some(Kind::String)) => analyzer = Some(p.text().to_owned()),
            ("filter", Some(Kind::StartObject)) => {
                filter_rule = Some(filter(p).map_err(|e| failed(p, R, name, e))?);
            }
            // ALLOC: one field name a rule.
            ("use_field", Some(Kind::String)) => use_field = Some(p.text().to_owned()),
            _ => return Err(type_error(p, R, name, kind)),
        }
    }
    let Some(query) = query else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal("Required [query]".to_owned()));
    };
    let mode = build_mode(R, ordered, mode.as_deref())?;
    // ALLOC: one box a rule.
    Ok(Rule::Match(Box::new(MatchRule {
        query,
        max_gaps,
        mode,
        analyzer,
        filter: filter_rule,
        use_field,
    })))
}

const ANY_OF_FIELDS: [&str; 2] = ["intervals", "filter"];

/// `Disjunction.PARSER`: the parser is on the rule's name.
fn any_of(p: &mut Parser<'_>) -> Result<Rule, DslError> {
    const R: &str = "any_of";
    start_object(p, R)?;
    let mut rules = None;
    let mut filter_rule = None;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !ANY_OF_FIELDS.contains(&name) {
            return Err(unknown(p, R, name, &ANY_OF_FIELDS));
        }
        let kind = p.next_token();
        match (name, kind) {
            ("intervals", Some(k @ (Kind::StartArray | Kind::StartObject))) => {
                rules = Some(rule_list(p, k).map_err(|e| failed(p, R, name, e))?);
            }
            ("filter", Some(Kind::StartObject)) => {
                filter_rule = Some(filter(p).map_err(|e| failed(p, R, name, e))?);
            }
            _ => return Err(type_error(p, R, name, kind)),
        }
    }
    let Some(rules) = rules else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal("Required [intervals]".to_owned()));
    };
    Ok(Rule::AnyOf(rules, filter_rule))
}

const ALL_OF_FIELDS: [&str; 5] = ["ordered", "mode", "intervals", "max_gaps", "filter"];

/// `Combine.PARSER`: the parser is on the rule's name.
fn all_of(p: &mut Parser<'_>) -> Result<Rule, DslError> {
    const R: &str = "all_of";
    start_object(p, R)?;
    let mut rules = None;
    let mut max_gaps = -1;
    let mut ordered = None;
    let mut mode: Option<String> = None;
    let mut filter_rule = None;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !ALL_OF_FIELDS.contains(&name) {
            return Err(unknown(p, R, name, &ALL_OF_FIELDS));
        }
        let kind = p.next_token();
        match (name, kind) {
            ("intervals", Some(k @ (Kind::StartArray | Kind::StartObject))) => {
                rules = Some(rule_list(p, k).map_err(|e| failed(p, R, name, e))?);
            }
            ("max_gaps", Some(Kind::Number | Kind::String)) => {
                max_gaps = int_value(p).map_err(|e| failed(p, R, name, e))?;
            }
            ("ordered", Some(Kind::Bool | Kind::String)) => {
                ordered = Some(bool_value(p).map_err(|e| failed(p, R, name, e))?);
            }
            // ALLOC: one mode a rule.
            ("mode", Some(Kind::String)) => mode = Some(p.text().to_owned()),
            ("filter", Some(Kind::StartObject)) => {
                filter_rule = Some(filter(p).map_err(|e| failed(p, R, name, e))?);
            }
            _ => return Err(type_error(p, R, name, kind)),
        }
    }
    let Some(rules) = rules else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal("Required [intervals]".to_owned()));
    };
    let mode = build_mode(R, ordered, mode.as_deref())?;
    // ALLOC: one box a rule.
    Ok(Rule::AllOf(Box::new(AllOf {
        rules,
        mode,
        max_gaps,
        filter: filter_rule,
    })))
}

#[cfg(test)]
#[path = "intervals_tests.rs"]
mod tests;
