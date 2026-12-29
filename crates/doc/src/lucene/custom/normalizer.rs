//! Normalizers: `index.analysis.normalizer.<name>`, a keyword tokenizer with
//! the char filters and token filters that can normalise a term, as
//! OpenSearch builds them.

use lucene_analysis::Analyzer;
use lucene_analysis::factory::CustomAnalyzer;

use super::table::{self, Kind, Resources};
use super::{AnalysisError, Definitions, Params, factory, one, resolve};

/// The token filters OpenSearch lets a normalizer use that this node builds.
const FILTERS: &[&str] = &["lowercase", "uppercase", "asciifolding", "trim", "elision"];

/// The char filters a normalizer may use.
const CHAR_FILTERS: &[&str] = &["mapping", "pattern_replace"];

pub(super) fn build(
    name: &str,
    params: &Params,
    defs: &Definitions,
) -> Result<Analyzer, AnalysisError> {
    let at = |what: &str| format!("normalizer [{name}] {what}");
    if matches!(name, "default" | "lowercase") {
        return Err(AnalysisError::new(at(
            "replaces a normalizer this node provides, which it does not support yet",
        )));
    }
    match one(params, "type").unwrap_or("custom") {
        "custom" => {}
        other => {
            return Err(AnalysisError::new(at(&format!(
                "has type [{other}], which this node does not define; use type [custom]"
            ))));
        }
    }
    for key in params.keys() {
        if !matches!(key.as_str(), "type" | "filter" | "char_filter") {
            return Err(AnalysisError::new(at(&format!(
                "has parameter [{key}], which a normalizer does not take"
            ))));
        }
    }
    let empty = Params::new();
    let mut resources = Resources::bounded_by(defs.limits);
    let tok = table::translate(
        Kind::Tokenizer,
        "keyword",
        &empty,
        "keyword",
        &mut resources,
    )?;
    let mut chars = Vec::new();
    for cf in params.get("char_filter").into_iter().flatten() {
        let (kind, cparams) = resolve(Kind::CharFilter, cf, defs, &empty);
        if !CHAR_FILTERS.contains(&kind.as_str()) {
            return Err(AnalysisError::new(at(&format!(
                "char filter [{cf}] of type [{kind}] cannot normalise a term"
            ))));
        }
        let built = table::translate(Kind::CharFilter, &kind, cparams, cf, &mut resources)?;
        chars.push((cf.as_str(), built));
    }
    let mut filters = Vec::new();
    for f in params.get("filter").into_iter().flatten() {
        let (kind, fparams) = resolve(Kind::Filter, f, defs, &empty);
        if !FILTERS.contains(&kind.as_str())
            || (kind == "asciifolding" && one(fparams, "preserve_original") == Some("true"))
        {
            return Err(AnalysisError::new(at(&format!(
                "filter [{f}] of type [{kind}] cannot normalise a term"
            ))));
        }
        let built = table::translate(Kind::Filter, &kind, fparams, f, &mut resources)?;
        filters.push((f.as_str(), built));
    }
    let mut builder = CustomAnalyzer::builder_with_loader(Box::new(resources.loader()))
        .with_tokenizer_args(tok.0, tok.1)
        .map_err(|e| factory(&at("tokenizer"), "keyword", &e))?;
    for (cf, (spi, args)) in chars {
        builder = builder
            .add_char_filter_args(spi, args)
            .map_err(|e| factory(&at("char filter"), cf, &e))?;
    }
    for (f, (spi, args)) in filters {
        builder = builder
            .add_token_filter_args(spi, args)
            .map_err(|e| factory(&at("filter"), f, &e))?;
    }
    builder
        .build()
        .map(CustomAnalyzer::into_analyzer)
        .map_err(|e| factory(&at("build"), "", &e))
}

/// The one term `analyzer` makes of `text`, as `KeywordFieldMapper.normalizeValue`
/// reads it.
///
/// # Errors
///
/// The message OpenSearch gives when the stream makes no term or several.
pub fn normalize(analyzer: &Analyzer, text: &str) -> Result<String, AnalysisError> {
    let mut tokens = analyzer.analyze(text).into_iter();
    match (tokens.next(), tokens.next()) {
        (Some(t), None) => Ok(t.term),
        (None, _) => Err(AnalysisError::new(
            "The normalization token stream is expected to produce exactly 1 token, but got 0",
        )),
        (Some(_), Some(_)) => Err(AnalysisError::new(
            "The normalization token stream is expected to produce exactly 1 token, but got 2 or more",
        )),
    }
}
