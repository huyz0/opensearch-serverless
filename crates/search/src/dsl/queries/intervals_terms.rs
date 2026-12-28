//! The `intervals` rules that expand to terms: `prefix`, `wildcard`,
//! `regexp` and `fuzzy`.
//!
//! Ported from the `Prefix`, `Wildcard`, `Regexp` and `Fuzzy` providers of
//! `IntervalsSourceProvider` (server/src/main/java/org/opensearch/index/
//! query/IntervalsSourceProvider.java) at OpenSearch 3.10.0: each `PARSER`
//! with its messages, and `getSource` over the engine's multi-term interval
//! sources, with `TextFieldType.intervals(text, 0, UNORDERED, analyzer,
//! true)` for `prefix`.

use lucene_search::intervals::{Intervals as Src, IntervalsSource};

use super::Fuzziness;
use super::intervals::{Rule, failed, start_object, type_error, unknown};
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, int_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, unsupported};

/// `IntervalsSource`'s `DEFAULT_MAX_EXPANSIONS`, which `Intervals.prefix`,
/// `Intervals.wildcard` and `Intervals.multiterm` use when given none, and
/// which `Fuzzy` passes to its `FuzzyQuery`.
pub const DEFAULT_MAX_EXPANSIONS: usize = 128;

/// One term-expanding rule.
#[derive(Clone, Debug, PartialEq)]
pub enum TermRule {
    /// `prefix`.
    Prefix {
        /// `prefix`.
        prefix: String,
        /// `analyzer`.
        analyzer: Option<String>,
        /// `use_field`.
        use_field: Option<String>,
    },
    /// `wildcard`.
    Wildcard {
        /// `pattern`.
        pattern: String,
        /// `analyzer`.
        analyzer: Option<String>,
        /// `use_field`.
        use_field: Option<String>,
        /// `max_expansions`.
        max_expansions: Option<i32>,
    },
    /// `regexp`, with the default flags.
    Regexp {
        /// `pattern`.
        pattern: String,
        /// `use_field`.
        use_field: Option<String>,
        /// `max_expansions`.
        max_expansions: Option<i32>,
        /// `case_insensitive`.
        case_insensitive: bool,
    },
    /// `fuzzy`.
    Fuzzy {
        /// `term`.
        term: String,
        /// `prefix_length`.
        prefix_length: i32,
        /// `transpositions`.
        transpositions: bool,
        /// `fuzziness`.
        fuzziness: Fuzziness,
        /// `analyzer`.
        analyzer: Option<String>,
        /// `use_field`.
        use_field: Option<String>,
    },
}

impl TermRule {
    /// `use_field`, which `extractFields` reports.
    pub fn use_field(&self) -> Option<&str> {
        match self {
            TermRule::Prefix { use_field, .. }
            | TermRule::Wildcard { use_field, .. }
            | TermRule::Regexp { use_field, .. }
            | TermRule::Fuzzy { use_field, .. } => use_field.as_deref(),
        }
    }
}

const PREFIX_FIELDS: [&str; 3] = ["prefix", "analyzer", "use_field"];
const WILDCARD_FIELDS: [&str; 4] = ["pattern", "analyzer", "use_field", "max_expansions"];
const REGEXP_FIELDS: [&str; 6] = [
    "pattern",
    "flags",
    "flags_value",
    "use_field",
    "max_expansions",
    "case_insensitive",
];
const FUZZY_FIELDS: [&str; 6] = [
    "term",
    "prefix_length",
    "transpositions",
    "fuzziness",
    "analyzer",
    "use_field",
];

/// The values one rule's object may hold, as its `PARSER` declares them.
#[derive(Default)]
struct Read {
    text: Option<String>,
    analyzer: Option<String>,
    use_field: Option<String>,
    max_expansions: Option<i32>,
    case_insensitive: bool,
    prefix_length: Option<i32>,
    transpositions: Option<bool>,
    fuzziness: Option<Fuzziness>,
    /// `flags` was ALL (or empty, which `RegexpFlag.resolveValue` reads as ALL).
    flags_all: Option<bool>,
    flags_value: Option<i32>,
}

/// The `PARSER` of rule `name`: the parser is on the rule's name, and ends
/// on the rule object's end.
pub fn parse(p: &mut Parser<'_>, name: &str) -> Result<Rule, DslError> {
    let (rule, fields, required): (&str, &[&str], &str) = match name {
        "prefix" => ("prefix", &PREFIX_FIELDS, "prefix"),
        "wildcard" => ("wildcard", &WILDCARD_FIELDS, "pattern"),
        "regexp" => ("regexp", &REGEXP_FIELDS, "pattern"),
        _ => ("fuzzy", &FUZZY_FIELDS, "term"),
    };
    start_object(p, rule)?;
    let mut read = Read::default();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let field = p.text();
        if !fields.contains(&field) {
            return Err(unknown(p, rule, field, fields));
        }
        let kind = p.next_token();
        let as_int = |p: &Parser<'_>| int_value(p).map_err(|e| failed(p, rule, field, e));
        match (field, kind) {
            ("prefix" | "pattern" | "term", Some(Kind::String)) => {
                // ALLOC: one text a rule.
                read.text = Some(p.text().to_owned());
            }
            // ALLOC: one analyzer name a rule.
            ("analyzer", Some(Kind::String)) => read.analyzer = Some(p.text().to_owned()),
            // ALLOC: one field name a rule.
            ("use_field", Some(Kind::String)) => read.use_field = Some(p.text().to_owned()),
            ("max_expansions", Some(Kind::Number | Kind::String)) => {
                read.max_expansions = Some(as_int(p)?);
            }
            ("prefix_length", Some(Kind::Number | Kind::String)) => {
                read.prefix_length = Some(as_int(p)?);
            }
            ("case_insensitive", Some(Kind::Bool | Kind::String)) => {
                read.case_insensitive = bool_value(p).map_err(|e| failed(p, rule, field, e))?;
            }
            ("transpositions", Some(Kind::Bool | Kind::String)) => {
                read.transpositions = Some(bool_value(p).map_err(|e| failed(p, rule, field, e))?);
            }
            ("fuzziness", Some(k)) if k.is_value() => {
                read.fuzziness = Some(
                    super::term_level::parse_fuzziness(p).map_err(|e| failed(p, rule, field, e))?,
                );
            }
            ("flags", Some(Kind::String)) => {
                let flags = p.text();
                read.flags_all = Some(flags.is_empty() || flags.eq_ignore_ascii_case("ALL"));
            }
            ("flags_value", Some(Kind::Number | Kind::String)) => {
                read.flags_value = Some(as_int(p)?);
            }
            _ => return Err(type_error(p, rule, field, kind)),
        }
    }
    let Some(text) = read.text else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!("Required [{required}]")));
    };
    // `flags_value` wins over `flags`; only `RegExp.ALL` is served.
    let all = match (read.flags_value, read.flags_all) {
        (Some(v), _) => v == lucene_util::automaton::RegExp::ALL,
        (None, Some(all)) => all,
        (None, None) => true,
    };
    if !all {
        return Err(DslError::unsupported(
            "a [regexp] interval rule with syntax flags other than [ALL]",
        ));
    }
    // `Wildcard` and `Regexp` read a `max_expansions` of 0 or less as none.
    let max_expansions = read.max_expansions.filter(|n| *n > 0);
    let term = match rule {
        "prefix" => TermRule::Prefix {
            prefix: text,
            analyzer: read.analyzer,
            use_field: read.use_field,
        },
        "wildcard" => TermRule::Wildcard {
            pattern: text,
            analyzer: read.analyzer,
            use_field: read.use_field,
            max_expansions,
        },
        "regexp" => TermRule::Regexp {
            pattern: text,
            use_field: read.use_field,
            max_expansions,
            case_insensitive: read.case_insensitive,
        },
        _ => TermRule::Fuzzy {
            term: text,
            // `FuzzyQueryBuilder`'s defaults.
            prefix_length: read.prefix_length.unwrap_or(0),
            transpositions: read.transpositions.unwrap_or(true),
            fuzziness: read.fuzziness.unwrap_or(Fuzziness::AUTO),
            analyzer: read.analyzer,
            use_field: read.use_field,
        },
    };
    // ALLOC: one box a rule.
    Ok(Rule::Terms(Box::new(term)))
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `getSource`: the rule's terms over `field`, or over `use_field` in its
/// place, as an interval source.
pub fn source(
    cx: &QueryContext<'_>,
    rule: &TermRule,
    field: &str,
    positions: impl Fn(&str) -> Result<(), Failure>,
) -> Result<IntervalsSource, Failure> {
    let target = rule.use_field().unwrap_or(field);
    positions(target)?;
    let engine = |e: lucene_search::Error| super::geo_distance::engine_refusal(&e);
    let s = match rule {
        TermRule::Prefix {
            prefix, analyzer, ..
        } => {
            let term = normalized(cx, analyzer.as_deref(), target, prefix)?;
            Src::prefix(term, DEFAULT_MAX_EXPANSIONS).map_err(engine)?
        }
        TermRule::Wildcard {
            pattern,
            analyzer,
            max_expansions,
            ..
        } => {
            let term = normalized(cx, analyzer.as_deref(), target, pattern)?;
            Src::wildcard(term, expansions(*max_expansions)).map_err(engine)?
        }
        TermRule::Regexp {
            pattern,
            max_expansions,
            case_insensitive,
            ..
        } => {
            let max = expansions(*max_expansions);
            if *case_insensitive {
                let automaton = super::case_insensitive::regexp_automaton(pattern)?;
                Src::multiterm(automaton, false, max, pattern).map_err(engine)?
            } else {
                Src::regexp(pattern, max).map_err(engine)?
            }
        }
        TermRule::Fuzzy {
            term,
            prefix_length,
            transpositions,
            fuzziness,
            analyzer,
            ..
        } => {
            let normalized = normalized(cx, analyzer.as_deref(), target, term)?;
            let normalized = String::from_utf8(normalized)
                // ALLOC: error path; one message.
                .map_err(|e| illegal(format!("the normalized term is not UTF-8: {e}")))?;
            Src::fuzzy_term(
                &normalized,
                i32::from(fuzziness.as_distance(term)),
                *prefix_length,
                *transpositions,
                DEFAULT_MAX_EXPANSIONS,
            )
            .map_err(engine)?
        }
    };
    Ok(match rule.use_field() {
        // ALLOC: the field name, once a rule.
        Some(f) => Src::fix_field(f, s),
        None => s,
    })
}

/// `max_expansions` (positive, as the parser keeps it), or the default;
/// the engine refuses one past the clause limit.
fn expansions(max: Option<i32>) -> usize {
    max.and_then(|n| usize::try_from(n).ok())
        .unwrap_or(DEFAULT_MAX_EXPANSIONS)
}

/// `analyzer.normalize(field, text)` with the field's search analyzer or the
/// rule's: only the standard analyzer (and a field with no pinned one) is
/// run here.
fn normalized(
    cx: &QueryContext<'_>,
    analyzer: Option<&str>,
    field: &str,
    text: &str,
) -> Result<Vec<u8>, Failure> {
    let pinned = cx.mapping.get(field).and_then(|f| f.analyzer.as_deref());
    if analyzer.is_none() && cx.mapping.get(field).is_some_and(|f| f.diverges()) {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "a term-expanding [intervals] rule on field [{field}], which reads a query apart from its index analyzer"
        )));
    }
    match (analyzer, pinned) {
        (Some("standard"), _) | (None, None) => {}
        (Some(other), _) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "an [intervals] rule with analyzer [{other}]"
            )));
        }
        (None, Some(pin)) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "a term-expanding [intervals] rule on field [{field}], which pins the analyzer [{pin}]"
            )));
        }
    }
    cx.analyzer
        .normalize(field, text)
        // ALLOC: error path; one message.
        .map_err(|e| illegal(format!("Error normalizing interval text: {e}")))
}

#[cfg(test)]
#[path = "intervals_terms_tests.rs"]
mod tests;
