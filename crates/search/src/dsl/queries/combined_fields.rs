//! `combined_fields`: a text analysed once and each of its terms searched
//! across several text fields as if they were one (BM25F).
//!
//! Ported from `CombinedFieldsQueryBuilder`'s parser, `doToQuery` and its
//! `Builder` (server/src/main/java/org/opensearch/index/query/CombinedFieldsQueryBuilder.java)
//! at OpenSearch 3.10.0, over the engine's `CombinedFieldQuery`.

use std::collections::HashMap;

use lucene_search::extended_query::{CombinedFieldQuery, ExtendedQuery};
use lucene_search::query_visitor::Occur;
use lucene_search::{BooleanQuery, Clause};

use super::More;
use super::distance_feature::type_name;
use super::full_text::MAX_LISTED_FIELDS;
use super::full_text_build::resolve;
use crate::dsl::bool_query::MAX_CLAUSES;
use crate::dsl::error::DslError;
use crate::dsl::query::{Operator, parse_operator};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value, suggest};
use crate::failure::Failure;
use crate::lucene_query::{
    QueryContext, apply_min_should_match, match_none, text_query, unsupported,
};
use crate::mapping::FieldType;

/// The query's name.
const NAME: &str = "combined_fields";

/// The fields `combined_fields`'s parser declares.
const DECLARED: [&str; 6] = [
    "query",
    "fields",
    "operator",
    "minimum_should_match",
    "boost",
    "_name",
];

/// A parsed `combined_fields` query.
#[derive(Clone, Debug, PartialEq)]
pub struct CombinedFields {
    /// `query`.
    pub query: String,
    /// `fields`: each name and its weight, in the order listed.
    pub fields: Vec<(String, f32)>,
    /// Whether each entry of `fields` was written with a `^weight`.
    pub weighted: Vec<bool>,
    /// `operator`.
    pub operator: Operator,
    /// `minimum_should_match`, as written.
    pub minimum_should_match: Option<String>,
}

fn type_error(p: &Parser<'_>, name: &str, kind: Option<Kind>) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[{NAME}] {name} doesn't support values of type: {}",
            kind.map_or("null", Kind::name)
        ),
        None,
    )
}

/// `[combined_fields] failed to parse field [<name>]`, caused by `cause`,
/// as `ObjectParser.parseValue` wraps a field parser's failure.
fn failed(p: &Parser<'_>, name: &str, cause: DslError) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!("[{NAME}] failed to parse field [{name}]"),
        Some(cause),
    )
}

/// `Float.parseFloat`, with Java's syntax (`2f`, `0x1p3`, no `inf`).
fn parse_float(text: &str) -> Result<f32, DslError> {
    crate::dsl::search_after::java_float(text)
        .map_err(|why| DslError::Failure(Failure::plain("number_format_exception", why)))
}

/// The listed fields with their weights, and whether each had a `^`.
type Fields = (Vec<(String, f32)>, Vec<bool>);

/// `QueryParserHelper.parseFieldsAndWeights` of one entry: `name^weight`.
fn add_field(text: &str, fields: &mut Fields) -> Result<(), DslError> {
    let (name, weight) = match text.split_once('^') {
        Some((name, weight)) => (name, parse_float(weight)?),
        None => (text, 1.0),
    };
    if fields.0.len() >= MAX_LISTED_FIELDS {
        return Err(DslError::unsupported(
            // ALLOC: error path; one message.
            &format!("a [{NAME}] listing more than [{MAX_LISTED_FIELDS}] fields"),
        ));
    }
    // ALLOC: one name a listed field, at most MAX_LISTED_FIELDS.
    fields.0.push((name.to_owned(), weight));
    // ALLOC: one flag a listed field, as above.
    fields.1.push(text.contains('^'));
    Ok(())
}

/// `declareStringArray`: one string, or an array whose entries are read as
/// `parser.text()` reads them.
fn field_list(p: &mut Parser<'_>, kind: Kind) -> Result<Fields, DslError> {
    // ALLOC: one entry a listed field, at most MAX_LISTED_FIELDS.
    let mut fields = (Vec::new(), Vec::new());
    if kind == Kind::String {
        add_field(p.text(), &mut fields)?;
        return Ok(fields);
    }
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(fields),
            Some(Kind::String | Kind::Number | Kind::Bool) => add_field(p.text(), &mut fields)?,
            // `AbstractObjectParser.parseArray` takes no nested array.
            Some(Kind::StartArray) => {
                return Err(DslError::Failure(Failure::plain(
                    "illegal_state_exception",
                    "expected value but got [START_ARRAY]",
                )));
            }
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("Can't get text on a {}", k.name()),
                ));
            }
        }
    }
}

/// The `ConstructingObjectParser` of `combined_fields`: on the query
/// object's start, ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut query = None;
    // ALLOC: none until a field is listed.
    let mut fields: Fields = (Vec::new(), Vec::new());
    let mut operator = Operator::Or;
    let mut minimum_should_match = None;
    let mut boost = 1.0;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !DECLARED.contains(&name) {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[{NAME}] unknown field [{name}]{}",
                    suggest(name, &DECLARED)
                ),
                None,
            ));
        }
        let kind = p.next_token();
        match (name, kind) {
            // ALLOC: one text a query.
            ("query", Some(Kind::String)) => query = Some(p.text().to_owned()),
            ("fields", Some(k @ (Kind::String | Kind::StartArray))) => {
                fields = field_list(p, k).map_err(|e| failed(p, name, e))?;
            }
            ("operator", Some(Kind::String)) => {
                operator = parse_operator(p.text()).map_err(|e| failed(p, name, e))?;
            }
            ("minimum_should_match", Some(Kind::Null)) => minimum_should_match = None,
            ("minimum_should_match", Some(Kind::String | Kind::Number | Kind::Bool)) => {
                // ALLOC: one spec a query.
                minimum_should_match = Some(p.text().to_owned());
            }
            ("boost", Some(Kind::Number | Kind::String)) => {
                boost = float_value(p).map_err(|e| failed(p, name, e))?;
            }
            ("_name", Some(Kind::String)) => name_value(p)?,
            _ => return Err(type_error(p, name, kind)),
        }
    }
    let Some(query) = query else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal("Required [query]".to_owned()));
    };
    let q = CombinedFields {
        query,
        fields: fields.0,
        weighted: fields.1,
        operator,
        minimum_should_match,
    };
    // ALLOC: one box a combined_fields query.
    Ok(More::CombinedFields(Box::new(q), boost))
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `validateFieldType` over every resolved field, then
/// `validateAndGetSharedAnalyzer`.
fn check_fields(cx: &QueryContext<'_>, fields: &[(&str, f32)]) -> Result<(), Failure> {
    for (name, _) in fields {
        let Some(f) = cx.field(name)? else {
            continue;
        };
        match &f.ty {
            FieldType::Text => {}
            FieldType::Unsupported(_) => {
                // ALLOC: error path; one message.
                return Err(unsupported(&format!(
                    "[{NAME}] on {} [{name}]",
                    f.ty.refusal_name()
                )));
            }
            other => {
                // ALLOC: error path; one message.
                return Err(illegal(format!(
                    "Field [{name}] of type [{}] does not support [{NAME}] queries",
                    type_name(other)
                )));
            }
        }
    }
    let mut shared: Option<Option<&str>> = None;
    for (name, _) in fields {
        let Some(f) = cx.field(name)? else {
            continue;
        };
        if f.diverges() {
            return Err(illegal(
                // ALLOC: error path; one message.
                format!(
                    "[{NAME}] on field [{name}], which reads a query apart from its index analyzer, is not supported by this node yet"
                ),
            ));
        }
        let analyzer = f.analyzer.as_deref();
        if shared.is_some_and(|s| s != analyzer) {
            return Err(illegal(
                // ALLOC: error path; one message.
                format!("All fields in [{NAME}] query must have the same search analyzer"),
            ));
        }
        shared = Some(analyzer);
    }
    Ok(())
}

/// The `CombinedFieldQuery`s a query's terms make, counted as the
/// searcher's clause limit counts each field of each term.
struct Combiner<'a> {
    fields: &'a [(&'a str, f32)],
    occur: Occur,
    clauses: usize,
}

impl Combiner<'_> {
    /// `CombinedFieldQuery.Builder(term)` with every field added.
    fn term(&mut self, term: Vec<u8>) -> Result<Clause, Failure> {
        self.clauses = self.clauses.saturating_add(self.fields.len());
        if self.clauses > MAX_CLAUSES {
            return Err(Failure::plain(
                "too_many_nested_clauses",
                // ALLOC: error path; one message.
                format!(
                    "Query contains too many nested clauses; maxClauseCount is set to {MAX_CLAUSES}"
                ),
            ));
        }
        // ALLOC: one query a term, bounded by the clause limit above.
        let q = CombinedFieldQuery::new(term, self.fields.iter().copied())
            // ALLOC: error path; one message.
            .map_err(|e| illegal(e.to_string()))?;
        // ALLOC: one box a term of the query.
        Ok(Clause::Extended(Box::new(ExtendedQuery::CombinedField(q))))
    }

    /// `Builder.newSynonymQuery`: each term its own `CombinedFieldQuery`,
    /// added to `into` with the operator's occur.
    fn synonyms(
        &mut self,
        terms: Vec<(Vec<u8>, f32)>,
        into: &mut BooleanQuery,
    ) -> Result<(), Failure> {
        for (term, _) in terms {
            let c = self.term(term)?;
            push(into, self.occur, c);
        }
        Ok(())
    }

    /// A clause of the analysed text, its terms made combined.
    fn swap(&mut self, c: Clause, into: &mut BooleanQuery) -> Result<(), Failure> {
        match c {
            // `newTermQuery`: one term's synonym query, which scores as its clause.
            Clause::Term(t) => {
                let c = self.term(t.term)?;
                push(into, self.occur, c);
                Ok(())
            }
            Clause::Extended(e) => match *e {
                ExtendedQuery::Synonym(s) => {
                    let mut inner = BooleanQuery::default();
                    self.synonyms(s.terms, &mut inner)?;
                    // ALLOC: one box a position with synonyms.
                    push(into, self.occur, Clause::Boolean(Box::new(inner)));
                    Ok(())
                }
                _ => Err(graph()),
            },
            _ => Err(graph()),
        }
    }
}

fn graph() -> Failure {
    unsupported("[combined_fields] of a text whose analysis is a token graph")
}

fn push(into: &mut BooleanQuery, occur: Occur, c: Clause) {
    match occur {
        Occur::Must => into.must.push(c),
        _ => into.should.push(c),
    }
}

/// `QueryParserHelper.parseFieldsAndWeights` over the listed entries: a
/// name keeps its later weight, multiplied by the earlier one only when the
/// later entry has no `^` (Java looks up the entry as written, not its name).
fn fold_weights(listed: &[(String, f32)], raw_weight: &[bool]) -> Vec<(String, f32)> {
    // ALLOC: one entry a listed name, at most MAX_LISTED_FIELDS.
    let mut out: Vec<(String, f32)> = Vec::with_capacity(listed.len());
    // ALLOC: one entry a listed name, as above.
    let mut at: HashMap<&str, usize> = HashMap::with_capacity(listed.len());
    for ((name, weight), had_caret) in listed.iter().zip(raw_weight) {
        match at.get(name.as_str()).and_then(|&i| out.get_mut(i)) {
            Some(entry) => {
                entry.1 = if *had_caret {
                    *weight
                } else {
                    weight * entry.1
                }
            }
            None => {
                at.insert(name, out.len());
                // ALLOC: one name a listed field, as above.
                out.push((name.clone(), *weight));
            }
        }
    }
    out
}

/// `doToQuery`.
pub fn build(cx: &QueryContext<'_>, q: &CombinedFields) -> Result<Clause, Failure> {
    let listed = fold_weights(&q.fields, &q.weighted);
    let fields = resolve(cx, &listed)?;
    let Some((placeholder, _)) = fields.first() else {
        return Ok(match_none());
    };
    check_fields(cx, &fields)?;
    let occur = match q.operator {
        Operator::Or => Occur::Should,
        Operator::And => Occur::Must,
    };
    let Some(analysed) = text_query(cx, placeholder, &q.query, occur, false, 0)? else {
        return Ok(match_none());
    };
    let mut combiner = Combiner {
        fields: &fields,
        occur,
        clauses: 0,
    };
    let mut out = BooleanQuery::default();
    match analysed {
        Clause::Boolean(b) => {
            let b = *b;
            for c in b.must.into_iter().chain(b.should) {
                combiner.swap(c, &mut out)?;
            }
        }
        // One position of synonyms: `analyzeBoolean` gives the synonym
        // query itself, to which the minimum then applies.
        Clause::Extended(e) if matches!(*e, ExtendedQuery::Synonym(_)) => {
            let ExtendedQuery::Synonym(s) = *e else {
                return Err(graph());
            };
            combiner.synonyms(s.terms, &mut out)?;
        }
        single => combiner.swap(single, &mut out)?,
    }
    let out = apply_min_should_match(out, q.minimum_should_match.as_deref())?;
    // ALLOC: one box a combined_fields query.
    Ok(Clause::Boolean(Box::new(out)))
}

#[cfg(test)]
#[path = "combined_fields_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "combined_fields_search_tests.rs"]
mod search_tests;
