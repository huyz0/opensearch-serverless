//! The writer's check of a stored percolator query, as
//! `PercolatorFieldMapper.parse` (modules/percolator, OpenSearch 3.10.0)
//! makes it: the query is parsed and built against the index mapping with the
//! reader's query parser, and a refusal fails the index request. A query that
//! reads another document (a `terms` lookup, a `wrapper`) is refused by the
//! parse, so verifying it from `_source` never reads one; so is a stored
//! script named by `id`, a documented difference from Java. A field the
//! mapping lacks is refused with Java's message, or read as `text` under
//! `index.percolator.map_unmapped_fields_as_text`.
//!
//! The built query is then analysed as `QueryAnalyzer.analyze` analyses it
//! (`processQuery`), and the writer indexes what it extracts. A build that
//! read something that can change before the query is verified (the time,
//! a field an extension analyses, a field read as text) is unknown.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lucene_analysis::Analyzer;
use oss_doc::document::{Extracted, PercolatorAnalyzer};
use oss_doc::mapping::{Mapping, MappingError};
use oss_ext::analyzer::Token;
use oss_reader::dsl::queries::More;
use oss_reader::dsl::tokens::Kind;
use oss_reader::dsl::{Query, Recorder, SearchSource};
use oss_reader::failure::Failure;
use oss_reader::lucene_query::{QueryContext, to_lucene};
use oss_reader::mapping::Mapping as ReaderMapping;
use oss_reader::percolate_analyze::{Analysis, analyze_built};
use oss_reader::pinned::PinnedTokens;
use oss_reader::unmapped::Unmapped;
use oss_rest::json::{Limits, Tokenizer};

/// The most bytes a stored query's recorded tokens may take: a document's
/// bound.
const MAX_QUERY_RECORDED_BYTES: usize = 4 << 20;

/// Checks the stored queries of one shard. It keeps the reader's form of
/// the last mapping it was shown, so a run of documents parses it once.
#[derive(Default)]
pub(crate) struct QueryCheck {
    last: Mutex<Option<(String, Arc<ReaderMapping>)>>,
    /// The index's `index.percolator.map_unmapped_fields_as_text`, which is
    /// not dynamic, so a shard reads it once.
    as_text: bool,
    /// The analyzers the index defines, which a stored query's text is analysed with.
    analysis: Option<Arc<oss_doc::lucene::custom::Registry>>,
}

/// A reader refusal as the writer reports it, its causes kept.
fn refusal(f: &Failure) -> MappingError {
    let e = MappingError::of_kind(f.kind, &f.reason);
    match &f.cause {
        Some(cause) => e.caused_by(refusal(cause)),
        None => e,
    }
}

impl QueryCheck {
    /// The check of an index whose setting maps a missing field as text, or
    /// refuses it.
    pub(crate) fn mapping_unmapped_as_text(as_text: bool) -> Self {
        Self {
            last: Mutex::default(),
            as_text,
            analysis: None,
        }
    }

    /// The check with the analyzers the index defines.
    pub(crate) fn with_analysis(
        mut self,
        analysis: Option<Arc<oss_doc::lucene::custom::Registry>>,
    ) -> Self {
        self.analysis = analysis;
        self
    }

    /// The reader's form of `mapping`.
    fn reader_mapping(&self, mapping: &Mapping) -> Result<Arc<ReaderMapping>, MappingError> {
        let json = mapping.to_json();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((seen, parsed)) = last.as_ref()
            && *seen == json
        {
            return Ok(Arc::clone(parsed));
        }
        // The writer took the mapping only with pins the index holds.
        let mut pins = mapping.ext_analyzer_names();
        if self.analysis.is_some() {
            // A name the index defines is read as a pin, as the reader reads it.
            pins.extend(mapping.custom_analyzer_names());
        }
        let parsed = Arc::new(ReaderMapping::from_json_pinned(&json, &pins).map_err(|e| {
            // ALLOC: error path; one message.
            MappingError::unsupported(&format!("a percolator query over this mapping: {e}"))
        })?);
        *last = Some((json, Arc::clone(&parsed)));
        Ok(parsed)
    }
}

/// Whether an index with these descriptor settings (JSON, flat or nested)
/// reads a stored query's missing field as text: its
/// `index.percolator.map_unmapped_fields_as_text`, and the default when it
/// sets none or one that does not parse.
pub(super) fn maps_unmapped_as_text(settings: &[u8]) -> bool {
    use oss_reader::unmapped::MAP_UNMAPPED_AS_TEXT;
    use oss_writer::mapping::json::{Json, parse};
    let Ok(Json::Obj(members)) = parse(settings) else {
        return false;
    };
    match super::publish_age::find(&members, MAP_UNMAPPED_AS_TEXT) {
        Some(Json::Bool(v)) => *v,
        Some(Json::Str(v)) => v == "true",
        _ => false,
    }
}

/// `query` read as a search body's `query`.
fn parse(query: &str) -> Result<Query, Failure> {
    // ALLOC: one body a stored query, bounded by the document's bytes.
    let body = format!("{{\"query\":{query}}}");
    let mut rec = Recorder::new(MAX_QUERY_RECORDED_BYTES);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(body.as_bytes(), &mut rec)
        .and_then(|()| t.finish(&mut rec))
        .map_err(|e| e.into_failure())?;
    refuse_stored_script(&rec)?;
    let source = SearchSource::parse(&rec).map_err(|e| e.into_failure())?;
    Ok(source.query.unwrap_or(Query::MatchAll { boost: 1.0 }))
}

/// Refuses a script named by `id`: the object under `script` in a `script`
/// or `script_score` object (the `script` query, the `script_score` query
/// and function), and `minimum_should_match_script`. Verifying from
/// `_source` would read the script again at every search, and it can
/// change or go after the query is indexed.
fn refuse_stored_script(rec: &Recorder) -> Result<(), Failure> {
    let mut p = rec.parser();
    // The key each open container is the value of; none in an array.
    // ALLOC: one entry an open container, within the tokenizer's depth limit.
    let mut open: Vec<Option<&str>> = Vec::new();
    while let Some(kind) = p.next_token() {
        match kind {
            Kind::StartObject | Kind::StartArray => {
                open.push(p.current_name());
            }
            Kind::EndObject | Kind::EndArray => {
                open.pop();
            }
            Kind::FieldName if p.text() == "id" && names_a_script(&open) => {
                p.next_token();
                return Err(Failure::plain(
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "the stored script [{}] is unsupported inside a percolator query: \
                         send the script as [source]",
                        p.text()
                    ),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether the innermost open object is a script object.
fn names_a_script(open: &[Option<&str>]) -> bool {
    matches!(
        open,
        [.., Some("minimum_should_match_script")]
            | [.., Some("script" | "script_score"), Some("script")]
    )
}

/// `PercolatorFieldMapper.verifyQuery`: `has_child` and `has_parent` are
/// refused, at the top or inside the compound queries Java looks into.
fn verify(query: &Query) -> Result<(), MappingError> {
    let refused = |name: &str| {
        Err(MappingError::of_kind(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            &format!("the [{name}] query is unsupported inside a percolator query"),
        ))
    };
    match query {
        Query::Named(named) => verify(&named.query),
        Query::Bool(b) => b
            .filter
            .iter()
            .chain(&b.must)
            .chain(&b.must_not)
            .chain(&b.should)
            .try_for_each(verify),
        Query::More(more) => match more.as_ref() {
            More::HasJoin(j, _) if j.child => refused("has_child"),
            More::HasJoin(..) => refused("has_parent"),
            More::ConstantScore { filter, .. } => verify(filter),
            More::FunctionScore(f, _) => f.query.as_ref().map_or(Ok(()), verify),
            More::Boosting {
                positive, negative, ..
            } => {
                verify(negative)?;
                verify(positive)
            }
            More::DisMax { queries, .. } => queries.iter().try_for_each(verify),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Text in a field an extension analyses, as the check reads it: no tokens.
/// The writer runs no analyzer extension, and the check keeps only whether
/// the query builds; the reader verifies the query from `_source` with the
/// field's own module.
struct NoTokens;

impl PinnedTokens for NoTokens {
    fn tokens(&self, _: &str, _: &str) -> Result<Vec<Token>, String> {
        // ALLOC: empty; no allocation.
        Ok(Vec::new())
    }
}

impl PercolatorAnalyzer for QueryCheck {
    fn analyze(
        &self,
        mapping: &Mapping,
        field: &str,
        query: &str,
    ) -> Result<Extracted, MappingError> {
        let _ = field;
        let reader_mapping = self.reader_mapping(mapping)?;
        let query = parse(query).map_err(|f| refusal(&f))?;
        verify(&query)?;
        let analyzer = Analyzer::standard(None);
        let volatile = AtomicBool::new(false);
        let cx = QueryContext {
            mapping: &reader_mapping,
            analyzer: &analyzer,
            max_doc: 0,
            knn: None,
            pinned: Some(&NoTokens),
            custom: self.analysis.as_deref(),
            now_millis: Some(super::now_millis().try_into().unwrap_or(i64::MAX)),
            shard: None,
            volatile: Some(&volatile),
            unmapped: if self.as_text {
                Unmapped::AsText
            } else {
                Unmapped::Refuse
            },
        };
        let built = to_lucene(&query, &cx).map_err(|f| refusal(&f))?;
        Ok(extracted(analyze_built(
            &built,
            volatile.load(Ordering::Relaxed),
        )))
    }
}

/// `processQuery`'s reading of `QueryAnalyzer.Result`.
fn extracted(a: Analysis) -> Extracted {
    if a.unknown {
        return Extracted::Unknown;
    }
    Extracted::Narrowed {
        // ALLOC: one entry an extracted term, bounded by the query's bytes.
        terms: a.terms.into_iter().collect(),
        verified: a.verified,
        match_all: a.match_all,
        msm: i64::try_from(a.msm).unwrap_or(i64::MAX),
    }
}

#[cfg(test)]
#[path = "percolator_check_tests.rs"]
mod tests;
