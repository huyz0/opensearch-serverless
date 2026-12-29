//! Custom analyzers: the `index.analysis.*` settings of an index built into
//! analyzers, the way OpenSearch's `AnalysisRegistry` builds them
//! ([ADR 0211](../../../../../docs/adr/0211-custom-analyzers-are-built-from-the-stock-analysis-settings.md)).
//!
//! The settings stay the flat keys the descriptor holds, which the Java
//! shell reads too. [`Registry::from_settings`] checks and builds every
//! analyzer once; a component or parameter it does not know is an error
//! naming it, never a silent fallback. The writer, the reader and `_analyze`
//! call this one function, so an indexed term and a searched term agree.

mod inline;
mod limits;
mod normalizer;
mod special;
mod stages;
mod synonyms;
mod table;

pub use inline::{Component, MAX_INLINE, analyzer as inline_analyzer};
pub use normalizer::normalize;
pub use stages::{Part, Staged, staged_inline};

use std::collections::BTreeMap;
use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_analysis::factory::CustomAnalyzer;

use crate::mapping::json::Json;

use table::{Kind, Resources};

/// The prefix of every analysis setting.
pub const PREFIX: &str = "index.analysis.";

/// The most bytes of analysis settings an index may hold.
pub const MAX_BYTES: usize = 64 * 1024;

/// The most analyzers an index may define.
pub const MAX_ANALYZERS: usize = 64;

/// The most components (tokenizers, filters, char filters) an index may define.
pub const MAX_COMPONENTS: usize = 256;

/// A setting the resolver refused, with OpenSearch's wording where it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisError(String);

impl AnalysisError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// The message, for an `illegal_argument_exception`.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AnalysisError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AnalysisError {}

/// A setting's value: one string, or the strings of an array.
type Params = BTreeMap<String, Vec<String>>;

/// What a definition's flat keys group into: `kind -> name -> params`.
#[derive(Default)]
struct Definitions {
    analyzers: BTreeMap<String, Params>,
    tokenizers: BTreeMap<String, Params>,
    filters: BTreeMap<String, Params>,
    char_filters: BTreeMap<String, Params>,
    normalizers: BTreeMap<String, Params>,
    limits: limits::Limits,
}

impl Definitions {
    fn read(settings: &[(String, Vec<String>)]) -> Result<Self, AnalysisError> {
        let mut out = Self {
            limits: limits::Limits::read(settings)?,
            ..Self::default()
        };
        let mut bytes = 0_usize;
        for (key, values) in settings {
            let Some(rest) = key.strip_prefix(PREFIX) else {
                continue;
            };
            if is_extension(key) {
                continue;
            }
            bytes = bytes
                .saturating_add(key.len())
                .saturating_add(values.iter().map(String::len).sum::<usize>());
            if bytes > MAX_BYTES {
                return Err(AnalysisError::new("the analysis settings are over 64 KiB"));
            }
            let (kind, rest) = rest.split_once('.').ok_or_else(|| bad_key(key))?;
            let (name, param) = rest.split_once('.').ok_or_else(|| bad_key(key))?;
            // A `/` would let a name stand for a keyword's normalizer in the
            // list of names a mapping is checked against.
            if name.contains('/') {
                return Err(bad_key(key));
            }
            let into = match kind {
                "analyzer" => &mut out.analyzers,
                "tokenizer" => &mut out.tokenizers,
                "filter" => &mut out.filters,
                "char_filter" => &mut out.char_filters,
                "normalizer" => &mut out.normalizers,
                _ => return Err(bad_key(key)),
            };
            // ALLOC: one entry a parameter, inside the 64 KiB bound.
            into.entry(name.to_owned())
                .or_default()
                .insert(param.to_owned(), values.clone());
        }
        if out.analyzers.len().saturating_add(out.normalizers.len()) > MAX_ANALYZERS {
            return Err(AnalysisError::new(format!(
                "at most {MAX_ANALYZERS} analyzers an index"
            )));
        }
        let components = out
            .tokenizers
            .len()
            .saturating_add(out.filters.len())
            .saturating_add(out.char_filters.len());
        if components > MAX_COMPONENTS {
            return Err(AnalysisError::new(format!(
                "at most {MAX_COMPONENTS} tokenizers, filters and char filters an index"
            )));
        }
        Ok(out)
    }

    fn of(&self, kind: Kind) -> &BTreeMap<String, Params> {
        match kind {
            Kind::Tokenizer => &self.tokenizers,
            Kind::Filter => &self.filters,
            Kind::CharFilter => &self.char_filters,
        }
    }
}

fn bad_key(key: &str) -> AnalysisError {
    AnalysisError::new(format!(
        "[{key}] is not an analysis setting this node reads"
    ))
}

/// Whether `key` is a pinned module's, which the extension tier reads.
fn is_extension(key: &str) -> bool {
    key.starts_with("index.analysis.analyzer.ext_")
}

/// Whether this module reads `key`: an analysis setting outside the pins,
/// or an index setting that bounds what one may define.
fn read_here(key: &str) -> bool {
    (key.starts_with(PREFIX) && !is_extension(key)) || limits::Limits::KEYS.contains(&key)
}

/// Whether any of `settings` defines analysis: the limits alone do not.
pub fn defines<'a>(mut keys: impl Iterator<Item = &'a str>) -> bool {
    keys.any(|k| k.starts_with(PREFIX) && !is_extension(k))
}

/// The analysis settings of a create's flat settings, whose arrays are
/// compact JSON text: each value as the strings it holds.
///
/// # Errors
///
/// An [`AnalysisError`] for a null value, or an array of anything but strings.
pub fn flat_of_create(
    settings: &[(String, Option<String>)],
) -> Result<Vec<(String, Vec<String>)>, AnalysisError> {
    let mut out = Vec::new();
    for (key, value) in settings {
        if !key.starts_with(PREFIX) || is_extension(key) {
            continue;
        }
        let value = value
            .as_deref()
            .ok_or_else(|| AnalysisError::new(format!("[{key}] has no value")))?;
        // ALLOC: one entry an analysis setting, inside the create's body bound.
        out.push((key.clone(), strings_of(key, value)?));
    }
    Ok(out)
}

fn strings_of(key: &str, value: &str) -> Result<Vec<String>, AnalysisError> {
    // An array arrives as compact JSON text; a pattern such as `[a-z]+` is
    // a scalar that happens to start with a bracket.
    if !value.starts_with('[')
        || !matches!(
            crate::mapping::json::parse(value.as_bytes()),
            Ok(Json::Arr(_))
        )
    {
        return Ok(vec![value.to_owned()]);
    }
    let bad = || {
        AnalysisError::new(format!(
            "[{key}] is an array of something other than strings"
        ))
    };
    match crate::mapping::json::parse(value.as_bytes()) {
        Ok(Json::Arr(items)) => items
            .into_iter()
            .map(|i| match i {
                Json::Str(s) | Json::Num(s) => Ok(s),
                Json::Bool(b) => Ok(b.to_string()),
                _ => Err(bad()),
            })
            .collect(),
        _ => Err(bad()),
    }
}

/// The analyzers a descriptor's settings (a JSON object of flat keys) define,
/// or none when it defines none.
///
/// # Errors
///
/// As [`Registry::from_settings`], and for settings that are not a JSON object.
pub fn from_descriptor(settings: &[u8]) -> Result<Option<Registry>, AnalysisError> {
    if !settings
        .windows(PREFIX.len())
        .any(|w| w == PREFIX.as_bytes())
    {
        return Ok(None);
    }
    let Ok(Json::Obj(members)) = crate::mapping::json::parse(settings) else {
        return Err(AnalysisError::new(
            "the index settings are not a JSON object",
        ));
    };
    let mut flat = Vec::new();
    for (key, value) in members {
        if !read_here(&key) {
            continue;
        }
        let values = match value {
            Json::Str(s) | Json::Num(s) => vec![s],
            Json::Bool(b) => vec![b.to_string()],
            Json::Arr(items) => items
                .into_iter()
                .map(|i| match i {
                    Json::Str(s) | Json::Num(s) => Ok(s),
                    _ => Err(AnalysisError::new(format!("[{key}] holds a non-string"))),
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err(bad_key(&key)),
        };
        // ALLOC: one entry an analysis setting, bounded by the descriptor.
        flat.push((key, values));
    }
    if !flat.iter().any(|(k, _)| k.starts_with(PREFIX)) {
        return Ok(None);
    }
    Registry::from_settings(&flat).map(Some)
}

/// The analyzers an index's settings define, by name.
#[derive(Default)]
pub struct Registry {
    analyzers: BTreeMap<String, Arc<Analyzer>>,
    normalizers: BTreeMap<String, Arc<Analyzer>>,
    /// The settings these were built from, which `explain` builds the stages of one from.
    settings: Vec<(String, Vec<String>)>,
}

impl Registry {
    /// Builds every analyzer `settings` define, bounded by the index's
    /// `index.max_ngram_diff` and `index.max_shingle_diff`. Other keys
    /// outside `index.analysis.`, and the `ext_` pins, are skipped.
    ///
    /// # Errors
    ///
    /// An [`AnalysisError`] for the first setting at fault: an unknown type,
    /// component or parameter, a tokenizer missing, a name that is not
    /// defined, a resource path, or a limit passed.
    pub fn from_settings(settings: &[(String, Vec<String>)]) -> Result<Self, AnalysisError> {
        let defs = Definitions::read(settings)?;
        // Every component the index defines is checked, referenced or not,
        // as OpenSearch builds them all when the index is created.
        let mut scratch = Resources::bounded_by(defs.limits);
        for kind in [Kind::Tokenizer, Kind::Filter, Kind::CharFilter] {
            for (name, params) in defs.of(kind) {
                let ty = one(params, "type").ok_or_else(|| {
                    AnalysisError::new(format!(
                        "Missing [type] setting for {} [{name}]",
                        kind.label()
                    ))
                })?;
                // A synonym filter is read through the chain it sits in, so
                // it is built with its analyzer.
                if kind == Kind::Filter && matches!(ty, "synonym" | "synonym_graph") {
                    special::synonym_settings(params, name)?;
                    continue;
                }
                table::translate(kind, ty, params, name, &mut scratch)?;
            }
        }
        let mut analyzers = BTreeMap::new();
        for (name, params) in &defs.analyzers {
            // ALLOC: one analyzer a definition, at most MAX_ANALYZERS.
            analyzers.insert(name.clone(), Arc::new(build(name, params, &defs)?));
        }
        let mut normalizers = BTreeMap::new();
        for (name, params) in &defs.normalizers {
            // ALLOC: one normalizer a definition, at most MAX_ANALYZERS.
            normalizers.insert(
                name.clone(),
                Arc::new(normalizer::build(name, params, &defs)?),
            );
        }
        // ALLOC: the settings again, inside the 64 KiB bound.
        let settings = settings
            .iter()
            .filter(|(k, _)| read_here(k))
            .cloned()
            .collect();
        Ok(Self {
            analyzers,
            normalizers,
            settings,
        })
    }

    /// The analyzer named `name`, when the index defines it.
    pub fn get(&self, name: &str) -> Option<&Analyzer> {
        self.analyzers.get(name).map(|a| &**a)
    }

    /// Removes and returns the analyzer named `name`.
    pub fn take(mut self, name: &str) -> Option<Analyzer> {
        self.analyzers
            .remove(name)
            .and_then(|a| Arc::try_unwrap(a).ok())
    }

    /// The normalizer named `name`: a keyword tokenizer with the char filters
    /// and filters it lists, which turns a keyword value into its one term.
    pub fn normalizer(&self, name: &str) -> Option<&Analyzer> {
        self.normalizers.get(name).map(|a| &**a)
    }

    /// A shared handle to the analyzer named `name`.
    pub fn analyzer_arc(&self, name: &str) -> Option<Arc<Analyzer>> {
        self.analyzers.get(name).cloned()
    }

    /// A shared handle to the normalizer named `name`.
    pub fn normalizer_arc(&self, name: &str) -> Option<Arc<Analyzer>> {
        self.normalizers.get(name).cloned()
    }

    /// The defined normalizer names, sorted.
    pub fn normalizer_names(&self) -> impl Iterator<Item = &str> {
        self.normalizers.keys().map(String::as_str)
    }

    /// The defined names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.analyzers.keys().map(String::as_str)
    }

    /// Whether no analyzer is defined.
    pub fn is_empty(&self) -> bool {
        self.analyzers.is_empty() && self.normalizers.is_empty()
    }
}

fn one<'p>(params: &'p Params, key: &str) -> Option<&'p str> {
    params.get(key).and_then(|v| v.first()).map(String::as_str)
}

/// One component: a definition of the index by this name, or an OpenSearch
/// built-in of the name with no parameters.
fn resolve<'d>(
    kind: Kind,
    name: &str,
    defs: &'d Definitions,
    empty: &'d Params,
) -> (String, &'d Params) {
    match defs.of(kind).get(name) {
        Some(params) => (one(params, "type").unwrap_or(name).to_owned(), params),
        None => (name.to_owned(), empty),
    }
}

fn build(name: &str, params: &Params, defs: &Definitions) -> Result<Analyzer, AnalysisError> {
    let at = |what: &str| format!("analyzer [{name}] {what}");
    if name.starts_with("default") || name == "standard" || super::builtin::is_builtin(name) {
        return Err(AnalysisError::new(at(
            "replaces an analyzer this node provides, which it does not support yet",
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
        if !matches!(
            key.as_str(),
            "type" | "tokenizer" | "filter" | "char_filter" | "position_increment_gap"
        ) {
            return Err(AnalysisError::new(at(&format!(
                "has parameter [{key}], which this node does not read"
            ))));
        }
    }
    let empty = Params::new();
    let tokenizer = one(params, "tokenizer")
        .ok_or_else(|| AnalysisError::new(at("must specify a tokenizer")))?;
    let mut resources = Resources::bounded_by(defs.limits);
    let (kind, tparams) = resolve(Kind::Tokenizer, tokenizer, defs, &empty);
    let tok = table::translate(Kind::Tokenizer, &kind, tparams, tokenizer, &mut resources)?;
    let mut chars = Vec::new();
    for cf in params.get("char_filter").into_iter().flatten() {
        let (kind, cparams) = resolve(Kind::CharFilter, cf, defs, &empty);
        let built = table::translate(Kind::CharFilter, &kind, cparams, cf, &mut resources)?;
        chars.push((cf.as_str(), built));
    }
    let mut filters = Vec::new();
    let mut prior: Vec<String> = Vec::new();
    for f in params.get("filter").into_iter().flatten() {
        let (kind, fparams) = resolve(Kind::Filter, f, defs, &empty);
        let built = if matches!(kind.as_str(), "synonym" | "synonym_graph") {
            let parts = synonyms::Parts {
                tokenizer: (tok.0, &tok.1),
                gap: one(params, "position_increment_gap"),
                char_filters: &chars,
                filters: &filters,
                kinds: &prior,
            };
            synonyms::synonym(kind == "synonym_graph", fparams, f, &mut resources, &parts)?
        } else {
            table::translate(Kind::Filter, &kind, fparams, f, &mut resources)?
        };
        filters.push((f.as_str(), built));
        // ALLOC: one name a filter of the analyzer, at most the settings bound.
        prior.push(kind);
    }
    let mut builder = CustomAnalyzer::builder_with_loader(Box::new(resources.loader()));
    builder = builder
        .with_tokenizer_args(tok.0, tok.1)
        .map_err(|e| factory(&at("tokenizer"), tokenizer, &e))?;
    if let Some(gap) = one(params, "position_increment_gap") {
        let gap: i32 = gap.parse().map_err(|_| {
            AnalysisError::new(at("has a position_increment_gap that is not a number"))
        })?;
        builder = builder
            .with_position_increment_gap(gap)
            .map_err(|e| factory(&at("position_increment_gap"), "", &e))?;
    }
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

fn factory(at: &str, component: &str, e: &lucene_analysis::factory::FactoryError) -> AnalysisError {
    if component.is_empty() {
        AnalysisError::new(format!("{at}: {}", e.message))
    } else {
        AnalysisError::new(format!("{at} [{component}]: {}", e.message))
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_components;
#[cfg(test)]
mod tests_stages;
#[cfg(test)]
mod tests_stemmers;
#[cfg(test)]
mod tests_synonym_chain;
