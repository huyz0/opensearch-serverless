//! `synonym` and `synonym_graph`: the rules are read through the analyzer
//! the filter sits in, as OpenSearch's `SynonymTokenFilterFactory` reads them
//! (`getChainAwareTokenFilterFactory`): the tokenizer, the char filters and
//! every filter before it, each as its `getSynonymFilter` gives it. The
//! engine's synonym factory reads rules through a tokenizer alone, so the map
//! is built here and handed over as entries.

use lucene_analysis::Analyzer;
use lucene_analysis::factory::{CustomAnalyzer, JavaArgs};
use lucene_analysis::synonym::{
    ENTRIES_FORMAT, SolrSynonymParser, SynonymMap, WordnetSynonymParser,
};

use super::AnalysisError;
use super::special::synonym_settings;
use super::table::Resources;

/// A component as the table translates it: the factory name and its arguments.
pub(super) type Built<'a> = (&'a str, (&'static str, JavaArgs));

/// What a synonym filter sits behind.
pub(super) struct Parts<'a> {
    /// The tokenizer's factory name and arguments.
    pub tokenizer: (&'static str, &'a JavaArgs),
    /// The analyzer's `position_increment_gap`, as written.
    pub gap: Option<&'a str>,
    /// The char filters, by their setting name.
    pub char_filters: &'a [Built<'a>],
    /// The filters before this one.
    pub filters: &'a [Built<'a>],
    /// The OpenSearch types of those filters.
    pub kinds: &'a [String],
}

/// Filters OpenSearch refuses to read synonyms through
/// (`getSynonymFilter` throws).
const NOT_READABLE: &[&str] = &[
    "word_delimiter",
    "word_delimiter_graph",
    "ngram",
    "edge_ngram",
    "shingle",
];

/// `synonym` and `synonym_graph`: `synonyms` (inline rules), `expand` and
/// `format`, read through the chain the filter sits in.
pub(super) fn synonym(
    graph: bool,
    params: &super::Params,
    name: &str,
    resources: &mut Resources,
    parts: &Parts<'_>,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    let rules = synonym_settings(params, name)?;
    let refuse = |what: &str| AnalysisError::new(format!("token filter [{name}]: {what}"));
    if let Some(kind) = parts
        .kinds
        .iter()
        .find(|k| NOT_READABLE.contains(&k.as_str()))
    {
        return Err(refuse(&format!(
            "Token filter [{kind}] cannot be used to parse synonyms"
        )));
    }
    let analyzer = rule_analyzer(parts, resources).map_err(|e| refuse(&e))?;
    let expand = params
        .get("expand")
        .and_then(|v| v.first())
        .is_none_or(|e| e == "true");
    let wordnet = params
        .get("format")
        .and_then(|v| v.first())
        .is_some_and(|f| f.eq_ignore_ascii_case("wordnet"));
    let text = rules.join("\n");
    let map = parse(&text, (wordnet, expand), &analyzer).map_err(|e| refuse(&e))?;
    let mut args = JavaArgs::new();
    args.put("synonyms", &resources.add(entries(&map)));
    args.put("format", ENTRIES_FORMAT);
    Ok((if graph { "synonymGraph" } else { "synonym" }, args))
}

/// The analyzer the rules are read through: the filters before the synonym
/// filter, but a `synonym` filter before it reads as nothing (only
/// `SynonymTokenFilterFactory` answers the identity filter; a `synonym_graph`
/// is applied) and `asciifolding` with `preserve_original` as without it
/// (`getSynonymFilter`).
fn rule_analyzer(parts: &Parts<'_>, resources: &Resources) -> Result<Analyzer, String> {
    let mut builder = CustomAnalyzer::builder_with_loader(Box::new(resources.loader()))
        // ALLOC: one copy of a tokenizer's arguments, inside the settings bound.
        .with_tokenizer_args(parts.tokenizer.0, parts.tokenizer.1.clone())
        .map_err(|e| e.message)?;
    if let Some(gap) = parts.gap {
        let gap: i32 = gap
            .parse()
            .map_err(|_| "the analyzer's position_increment_gap is not a number".to_owned())?;
        builder = builder
            .with_position_increment_gap(gap)
            .map_err(|e| e.message)?;
    }
    for (_, (spi, args)) in parts.char_filters {
        // ALLOC: one copy of a char filter's arguments, inside the settings bound.
        builder = builder
            .add_char_filter_args(spi, args.clone())
            .map_err(|e| e.message)?;
    }
    for ((_, (spi, args)), kind) in parts.filters.iter().zip(parts.kinds) {
        if kind == "synonym" {
            continue;
        }
        // ALLOC: one copy of a filter's arguments, inside the settings bound.
        let mut args = args.clone();
        if kind == "asciifolding" {
            args.put("preserveOriginal", "false");
        }
        builder = builder
            .add_token_filter_args(spi, args)
            .map_err(|e| e.message)?;
    }
    builder
        .build()
        .map(CustomAnalyzer::into_analyzer)
        .map_err(|e| e.message)
}

/// The map the rules build, read in Solr or WordNet format.
fn parse(
    text: &str,
    (wordnet, expand): (bool, bool),
    analyzer: &Analyzer,
) -> Result<SynonymMap, String> {
    let failed = |e: lucene_analysis::synonym::SynonymParseError| format!("{e:?}");
    if wordnet {
        let mut parser = WordnetSynonymParser::new(true, expand, analyzer);
        parser.parse(text).map_err(failed)?;
        parser.build().map_err(|e| e.to_string())
    } else {
        let mut parser = SolrSynonymParser::new(true, expand, analyzer);
        parser.parse(text).map_err(failed)?;
        parser.build().map_err(|e| e.to_string())
    }
}

/// The map's entries in the engine's entries format: one line per input,
/// `keepOrig`, the input and each output as the hex of its UTF-8, tab-separated.
fn entries(map: &SynonymMap) -> String {
    use std::fmt::Write;
    let hex = |out: &mut String, s: &str| {
        for b in s.bytes() {
            let _ = write!(out, "{b:02x}");
        }
    };
    // ALLOC: one line an entry, bounded by the rule limits of `synonym_settings`.
    let mut out = String::new();
    for (input, entry) in map.entries() {
        out.push(if entry.keep_orig { '1' } else { '0' });
        out.push('\t');
        hex(&mut out, &input);
        for ord in &entry.ords {
            out.push('\t');
            hex(&mut out, map.word(*ord));
        }
        out.push('\n');
    }
    out
}
