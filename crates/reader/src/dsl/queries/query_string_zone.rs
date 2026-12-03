//! What OpenSearch Dashboards' query bar sends with a `query_string`, as
//! `QueryStringQueryParser` (OpenSearch 3.10.0) builds it: a prefix analysed
//! under `analyze_wildcard` (`getPossiblyAnalyzedPrefixQuery`), date ranges
//! and date words read in `time_zone` (`getRangeQuerySingle`,
//! `getFieldQuery`), `_exists_:f` (`EXISTS_FIELD`), and the comparisons
//! (`bytes:>1000`).

use lucene_analysis::TokenStream as _;
use lucene_queryparser::ParsedQuery;
use lucene_queryparser::classic::{Overrides as _, QueryParserError};
use lucene_search::{BooleanQuery, Clause, DisjunctionMaxQuery, TermQuery};

use super::{Hooked, Leaves};
use crate::date::DateSpec;
use crate::dsl::queries::build;
use crate::dsl::query::Operator;
use crate::failure::Failure;
use crate::lucene_query::{field_type, match_none};
use crate::mapping::FieldType;

/// `getFieldQuery`'s `EXISTS_FIELD`.
const EXISTS_FIELD: &str = "_exists_";

impl Leaves<'_, '_> {
    /// `getFieldQuery`'s `>`, `>=`, `<` and `<=`: on a clause with a field,
    /// a word that starts with one is a range open at the other end.
    pub(super) fn comparison(
        &self,
        field: Option<&str>,
        first: char,
        text: &str,
    ) -> Option<Hooked> {
        if text.len() < 2 || !matches!(first, '>' | '<') {
            return None;
        }
        let equals = text.len() > 2 && text.as_bytes().get(1) == Some(&b'=');
        let rest = text.get(if equals { 2 } else { 1 }..)?;
        Some(if first == '>' {
            self.range_query(field, Some(rest), None, equals, true)
        } else {
            self.range_query(field, None, Some(rest), true, equals)
        })
    }

    /// How a range reads its bounds: in `time_zone` when the query names one.
    /// The zone is not `named`, so a range over a number ignores it, as
    /// Java's number `rangeQuery` does.
    pub(super) fn date_spec(&self) -> DateSpec {
        self.q
            .time_zone
            .map_or_else(DateSpec::default, |z| DateSpec {
                zone: z.fixed,
                region: z.region,
                ..DateSpec::default()
            })
    }

    /// `getFieldQuery`'s cases before the text is matched: `_exists_:f`, and,
    /// with a `time_zone`, a word on a date field as the inclusive range of
    /// that word.
    pub(super) fn special_word(
        &self,
        field: Option<&str>,
        text: &str,
        quoted: bool,
    ) -> Option<Hooked> {
        let field = field?;
        if field == EXISTS_FIELD {
            return Some(match build::exists(self.cx, text) {
                Ok(c) => Ok(Some(ParsedQuery::Other(c))),
                Err(e) => Err(self.stash(e)),
            });
        }
        // A comparison (`>x`, `<=x`) is a range Java builds first.
        let comparison = text.len() > 1 && text.starts_with(['>', '<']);
        // Java builds the date word only for `queryText.length() > 1`.
        let one_char = text.chars().nth(1).is_none();
        if quoted || comparison || one_char || self.q.time_zone.is_none() {
            return None;
        }
        // `context.fieldMapper(field)`: the one field the name maps.
        let date = self
            .cx
            .mapping
            .get(field)
            .is_some_and(|f| f.ty == FieldType::Date);
        date.then(|| self.range_query(Some(field), Some(text), Some(text), true, true))
    }

    /// `getPrefixQuery` under `analyze_wildcard`: each field's analysed
    /// prefix, a field that gives none left out, `null` when none does.
    pub(super) fn analyzed_prefixes(&self, field: Option<&str>, term: &str) -> Hooked {
        if !self.allow_leading_wildcard() && term.starts_with('*') {
            return Err(QueryParserError::parse_exception(
                "'*' not allowed as first character in PrefixQuery",
            ));
        }
        let fields = self.extract(field)?;
        if fields.is_empty() {
            return Ok(Some(ParsedQuery::Other(match_none())));
        }
        // ALLOC: one entry a resolved field, at most the mapping's fields.
        let mut disjuncts = Vec::with_capacity(fields.len());
        for (name, boost) in &fields {
            match self.analyzed_prefix(name, term) {
                Ok(Some(q)) => disjuncts.push(super::boosted(q, *boost)),
                Ok(None) => {}
                Err(e) if self.lenient => {
                    drop(e);
                    disjuncts.push(super::boosted(match_none(), *boost));
                }
                Err(e) => return Err(self.stash(e)),
            }
        }
        Ok(match disjuncts.len() {
            0 => None,
            1 => Some(ParsedQuery::Other(disjuncts.swap_remove(0))),
            // ALLOC: one box a dis_max over the fields.
            _ => Some(ParsedQuery::Other(Clause::DisjunctionMax(Box::new(
                DisjunctionMaxQuery::new(disjuncts, self.tie_breaker()),
            )))),
        })
    }

    /// `getPrefixQuerySingle` with `analyze_wildcard`: on a tokenized field,
    /// a term query of each token but the last and a prefix of the last;
    /// elsewhere the plain prefix. `None` when the text has no token.
    fn analyzed_prefix(&self, field: &str, term: &str) -> Result<Option<Clause>, Failure> {
        let plain = |t: &str| build::prefix_clause(self.cx, field, t);
        if field_type(self.cx, field)? != Some(&FieldType::Text) {
            return plain(&self.normalized(field, term, false)?).map(Some);
        }
        // A field that pins an analyzer is refused here, as every prefix there is.
        self.normalized(field, term, false)?;
        let tokens = self.tokens(field, term)?;
        let Some((last, rest)) = tokens.split_last() else {
            return Ok(None);
        };
        if rest.is_empty() {
            return plain(last).map(Some);
        }
        let and = self.q.operator == Operator::And;
        let mut b = BooleanQuery::default();
        let mut add = |c: Clause| {
            if and {
                b.must.push(c)
            } else {
                b.should.push(c)
            }
        };
        for t in rest {
            add(Clause::Term(TermQuery::new(field, t.as_bytes())));
        }
        add(plain(last)?);
        // ALLOC: one box a boolean of the tokens.
        Ok(Some(Clause::Boolean(Box::new(b))))
    }

    /// The tokens the standard analyzer makes of `text`, each its own
    /// position: the analyzer has no synonyms.
    fn tokens(&self, field: &str, text: &str) -> Result<Vec<String>, Failure> {
        let analysis = |e: lucene_analysis::AnalysisError| {
            // ALLOC: error path; one message.
            Failure::plain("illegal_argument_exception", e.to_string())
        };
        let mut ts = self
            .cx
            .analyzer
            .token_stream(field, text)
            .map_err(analysis)?;
        ts.reset().map_err(analysis)?;
        // ALLOC: one token a word of the term, at most the query's text.
        let mut out = Vec::new();
        while ts.increment_token().map_err(analysis)? {
            // ALLOC: one string a token, at most the query's text.
            out.push(ts.attributes().term().to_owned());
        }
        ts.end().map_err(analysis)?;
        Ok(out)
    }
}

#[cfg(test)]
#[path = "query_string_zone_tests.rs"]
mod tests;
