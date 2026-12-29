//! OpenSearch's component names and parameters, translated to the Lucene
//! analysis factories lucene-rust ports. Each row names the factory and the
//! parameters it takes; anything not in a row is refused by name.

use lucene_analysis::factory::{JavaArgs, MapResourceLoader};

use super::limits::Limits;
use super::special;
use super::{AnalysisError, Params};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    Tokenizer,
    Filter,
    CharFilter,
}

impl Kind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Kind::Tokenizer => "tokenizer",
            Kind::Filter => "token filter",
            Kind::CharFilter => "char filter",
        }
    }
}

/// The inline resources (word lists, mappings) the factories read by name.
#[derive(Default)]
pub(super) struct Resources {
    files: Vec<(String, String)>,
    /// The index's gram and shingle size differences.
    pub(super) limits: Limits,
}

impl Resources {
    /// No resources yet, sizes bounded by `limits`.
    pub(super) fn bounded_by(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }
}

impl Resources {
    pub(super) fn loader(&self) -> MapResourceLoader {
        self.files
            .iter()
            .fold(MapResourceLoader::new(), |l, (n, t)| {
                l.with(n, t.as_bytes())
            })
    }

    pub(super) fn add(&mut self, text: String) -> String {
        // ALLOC: one resource an inline list, inside the settings bound.
        let name = format!("inline-{}.txt", self.files.len());
        self.files.push((name.clone(), text));
        name
    }
}

/// How an OpenSearch parameter becomes a Lucene one.
#[derive(Clone, Copy)]
enum P {
    /// The value as it is.
    Plain(&'static str),
    /// A list joined with commas.
    Csv(&'static str),
    /// A list written as an inline resource, one entry a line; the argument
    /// names the resource.
    List(&'static str),
    /// A boolean the Lucene factory reads as `1` or `0`.
    Flag(&'static str),
    /// A boolean the Lucene factory reads as `true` or `false`.
    Bool(&'static str),
}

/// One component: OpenSearch name, factory name, parameter rows and the
/// defaults OpenSearch has that the factory does not.
struct Row {
    os: &'static str,
    spi: &'static str,
    params: &'static [(&'static str, P)],
    defaults: &'static [(&'static str, &'static str)],
}

const fn row(
    os: &'static str,
    spi: &'static str,
    params: &'static [(&'static str, P)],
    defaults: &'static [(&'static str, &'static str)],
) -> Row {
    Row {
        os,
        spi,
        params,
        defaults,
    }
}

const TOKENIZERS: &[Row] = &[
    row(
        "standard",
        "standard",
        &[("max_token_length", P::Plain("maxTokenLength"))],
        &[],
    ),
    row(
        "classic",
        "classic",
        &[("max_token_length", P::Plain("maxTokenLength"))],
        &[],
    ),
    row(
        "uax_url_email",
        "uax29UrlEmail",
        &[("max_token_length", P::Plain("maxTokenLength"))],
        &[],
    ),
    row(
        "keyword",
        "keyword",
        &[("buffer_size", P::Plain("maxTokenLen"))],
        &[],
    ),
    row("letter", "letter", &[], &[]),
    row(
        "whitespace",
        "whitespace",
        &[("max_token_length", P::Plain("maxTokenLen"))],
        &[],
    ),
    row(
        "ngram",
        "nGram",
        &[
            ("min_gram", P::Plain("minGramSize")),
            ("max_gram", P::Plain("maxGramSize")),
        ],
        &[("minGramSize", "1"), ("maxGramSize", "2")],
    ),
    row(
        "edge_ngram",
        "edgeNGram",
        &[
            ("min_gram", P::Plain("minGramSize")),
            ("max_gram", P::Plain("maxGramSize")),
        ],
        &[("minGramSize", "1"), ("maxGramSize", "2")],
    ),
    row(
        "path_hierarchy",
        "pathHierarchy",
        &[
            ("delimiter", P::Plain("delimiter")),
            ("replacement", P::Plain("replace")),
            ("reverse", P::Plain("reverse")),
            ("skip", P::Plain("skip")),
        ],
        &[],
    ),
    row(
        "pattern",
        "pattern",
        &[
            ("pattern", P::Plain("pattern")),
            ("group", P::Plain("group")),
        ],
        &[("pattern", "\\W+")],
    ),
];

const fn flag(os: &'static str, lucene: &'static str) -> (&'static str, P) {
    (os, P::Flag(lucene))
}

const WORD_DELIMITER: &[(&str, P)] = &[
    flag("generate_word_parts", "generateWordParts"),
    flag("generate_number_parts", "generateNumberParts"),
    flag("catenate_words", "catenateWords"),
    flag("catenate_numbers", "catenateNumbers"),
    flag("catenate_all", "catenateAll"),
    flag("split_on_case_change", "splitOnCaseChange"),
    flag("split_on_numerics", "splitOnNumerics"),
    flag("preserve_original", "preserveOriginal"),
    flag("stem_english_possessive", "stemEnglishPossessive"),
    ("protected_words", P::List("protected")),
];

const WORD_DELIMITER_GRAPH: &[(&str, P)] = &[
    flag("generate_word_parts", "generateWordParts"),
    flag("generate_number_parts", "generateNumberParts"),
    flag("catenate_words", "catenateWords"),
    flag("catenate_numbers", "catenateNumbers"),
    flag("catenate_all", "catenateAll"),
    flag("split_on_case_change", "splitOnCaseChange"),
    flag("split_on_numerics", "splitOnNumerics"),
    flag("preserve_original", "preserveOriginal"),
    flag("stem_english_possessive", "stemEnglishPossessive"),
    flag("ignore_keywords", "ignoreKeywords"),
    ("adjust_offsets", P::Bool("adjustOffsets")),
    ("protected_words", P::List("protected")),
];

const FILTERS: &[Row] = &[
    row("word_delimiter", "wordDelimiter", WORD_DELIMITER, &[]),
    row(
        "word_delimiter_graph",
        "wordDelimiterGraph",
        WORD_DELIMITER_GRAPH,
        &[],
    ),
    row(
        "snowball",
        "snowballPorter",
        &[("language", P::Plain("language"))],
        &[],
    ),
    row(
        "elision",
        "elision",
        &[
            ("articles", P::List("articles")),
            ("articles_case", P::Bool("ignoreCase")),
        ],
        &[],
    ),
    row(
        "keep",
        "keepWord",
        &[
            ("keep_words", P::List("words")),
            ("keep_words_case", P::Bool("ignoreCase")),
        ],
        &[],
    ),
    row(
        "keyword_marker",
        "keywordMarker",
        &[
            ("keywords", P::List("protected")),
            ("ignore_case", P::Bool("ignoreCase")),
        ],
        &[],
    ),
    row("remove_duplicates", "removeDuplicates", &[], &[]),
    row("lowercase", "lowercase", &[], &[]),
    row("uppercase", "upperCase", &[], &[]),
    row(
        "asciifolding",
        "asciiFolding",
        &[("preserve_original", P::Plain("preserveOriginal"))],
        &[],
    ),
    row("trim", "trim", &[], &[]),
    row("reverse", "reverseString", &[], &[]),
    row("porter_stem", "porterStem", &[], &[]),
    row("kstem", "kStem", &[], &[]),
    row("apostrophe", "apostrophe", &[], &[]),
    row("classic", "classic", &[], &[]),
    row(
        "length",
        "length",
        &[("min", P::Plain("min")), ("max", P::Plain("max"))],
        &[("min", "0"), ("max", "2147483647")],
    ),
    row(
        "truncate",
        "truncate",
        &[("length", P::Plain("prefixLength"))],
        &[("prefixLength", "10")],
    ),
    row(
        "limit",
        "limitTokenCount",
        &[
            ("max_token_count", P::Plain("maxTokenCount")),
            ("consume_all_tokens", P::Plain("consumeAllTokens")),
        ],
        &[("maxTokenCount", "1")],
    ),
    row(
        "ngram",
        "nGram",
        &[
            ("min_gram", P::Plain("minGramSize")),
            ("max_gram", P::Plain("maxGramSize")),
            ("preserve_original", P::Plain("preserveOriginal")),
        ],
        &[("minGramSize", "1"), ("maxGramSize", "2")],
    ),
    row(
        "edge_ngram",
        "edgeNGram",
        &[
            ("min_gram", P::Plain("minGramSize")),
            ("max_gram", P::Plain("maxGramSize")),
            ("preserve_original", P::Plain("preserveOriginal")),
        ],
        &[("minGramSize", "1"), ("maxGramSize", "2")],
    ),
    row(
        "shingle",
        "shingle",
        &[
            ("max_shingle_size", P::Plain("maxShingleSize")),
            ("min_shingle_size", P::Plain("minShingleSize")),
            ("output_unigrams", P::Plain("outputUnigrams")),
            (
                "output_unigrams_if_no_shingles",
                P::Plain("outputUnigramsIfNoShingles"),
            ),
            ("token_separator", P::Plain("tokenSeparator")),
            ("filler_token", P::Plain("fillerToken")),
        ],
        &[("maxShingleSize", "2")],
    ),
];

const CHAR_FILTERS: &[Row] = &[
    row(
        "html_strip",
        "htmlStrip",
        &[("escaped_tags", P::Csv("escapedTags"))],
        &[],
    ),
    row(
        "pattern_replace",
        "patternReplace",
        &[
            ("pattern", P::Plain("pattern")),
            ("replacement", P::Plain("replacement")),
        ],
        &[("replacement", "")],
    ),
];

fn rows(kind: Kind) -> &'static [Row] {
    match kind {
        Kind::Tokenizer => TOKENIZERS,
        Kind::Filter => FILTERS,
        Kind::CharFilter => CHAR_FILTERS,
    }
}

/// The factory name and arguments of a component of OpenSearch type `ty`
/// named `name` with `params`.
pub(super) fn translate(
    kind: Kind,
    ty: &str,
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    let label = kind.label();
    // The ones that take a list build a resource.
    match (kind, ty) {
        (Kind::Filter, "stop") => return special::stop(params, name, resources),
        (Kind::Filter, "stemmer") => return special::stemmer(params, name),
        (Kind::CharFilter, "mapping") => return special::mapping(params, name, resources),
        _ => {}
    }
    let Some(row) = rows(kind).iter().find(|r| r.os == ty) else {
        return Err(AnalysisError::new(format!(
            "Unknown {label} type [{ty}] for [{name}]: this node does not have it"
        )));
    };
    bounded(kind, ty, params, name, resources.limits)?;
    // Parameters OpenSearch refuses a definition without, so none silently
    // falls back to a default list.
    let required = match (kind, ty) {
        (Kind::Filter, "elision") => Some("articles"),
        (Kind::Filter, "keep") => Some("keep_words"),
        (Kind::Filter, "keyword_marker") => Some("keywords"),
        _ => None,
    };
    if let Some(key) = required.filter(|k| !params.contains_key(*k)) {
        return Err(AnalysisError::new(format!(
            "{label} [{name}] of type [{ty}] requires [{key}]"
        )));
    }
    let mut args = JavaArgs::new();
    for (k, v) in row.defaults {
        args.put(k, v);
    }
    for (key, values) in params {
        if key == "type" {
            continue;
        }
        if key.ends_with("_path") {
            return Err(AnalysisError::new(format!(
                "{label} [{name}]: [{key}] reads a file of the node, which this node does not have; give the list inline"
            )));
        }
        let Some((_, to)) = row.params.iter().find(|(os, _)| os == key) else {
            return Err(AnalysisError::new(format!(
                "{label} [{name}] of type [{ty}]: parameter [{key}] is not supported by this node yet"
            )));
        };
        match to {
            P::Plain(lucene) | P::Csv(lucene) => {
                args.put(lucene, &values.join(","));
            }
            P::List(lucene) => {
                if let Some(bad) = values
                    .iter()
                    .find(|v| v.contains('\n') || v.starts_with('#'))
                {
                    return Err(AnalysisError::new(format!(
                        "{label} [{name}]: [{key}] entry [{bad}] cannot be read as a list entry (a newline or a leading #)"
                    )));
                }
                args.put(lucene, &resources.add(values.join("\n")));
            }
            P::Flag(lucene) | P::Bool(lucene) => {
                let on = match (values.as_slice(), matches!(to, P::Flag(_))) {
                    ([v], flag) => match (v.trim(), flag) {
                        ("true", true) => "1",
                        ("false", true) => "0",
                        ("true", false) => "true",
                        ("false", false) => "false",
                        _ => "",
                    },
                    _ => "",
                };
                if on.is_empty() {
                    return Err(AnalysisError::new(format!(
                        "{label} [{name}]: [{key}] must be true or false"
                    )));
                }
                args.put(lucene, on);
            }
        }
    }
    Ok((row.spi, args))
}

/// The most a gram or shingle size may be: a size past it makes a token
/// count that grows with the text a document or query holds.
const MAX_SIZE: i64 = 100;

/// OpenSearch's `index.max_ngram_diff` and `index.max_shingle_diff` defaults.
pub(super) const MAX_NGRAM_DIFF: i64 = 1;
pub(super) const MAX_SHINGLE_DIFF: i64 = 3;

/// The size limits a definition must hold, as the Java checks the diffs at
/// create, and an absolute bound the Java does not have.
fn bounded(
    kind: Kind,
    ty: &str,
    params: &Params,
    name: &str,
    limits: Limits,
) -> Result<(), AnalysisError> {
    let num = |key: &str, default: i64| -> Result<i64, AnalysisError> {
        match params.get(key).and_then(|v| v.first()) {
            None => Ok(default),
            Some(v) => v.trim().parse::<i64>().map_err(|_| {
                AnalysisError::new(format!(
                    "{} [{name}]: [{key}] must be a whole number",
                    kind.label()
                ))
            }),
        }
    };
    let refuse = |what: String| AnalysisError::new(format!("{} [{name}]: {what}", kind.label()));
    match ty {
        "ngram" | "edge_ngram" => {
            let (min, max) = (num("min_gram", 1)?, num("max_gram", 2)?);
            if min < 1 || max < min || max > MAX_SIZE {
                return Err(refuse(format!(
                    "min_gram and max_gram must satisfy 1 <= min_gram <= max_gram <= {MAX_SIZE}"
                )));
            }
            if ty == "ngram" && max.saturating_sub(min) > limits.ngram_diff {
                return Err(refuse(format!(
                    "the difference between max_gram and min_gram must be at most {} (index.max_ngram_diff)",
                    limits.ngram_diff
                )));
            }
        }
        "shingle" => {
            let (min, max) = (num("min_shingle_size", 2)?, num("max_shingle_size", 2)?);
            let diff = Limits::shingle_span(min, max, params.get("output_unigrams"));
            if min < 2 || max < min || max > MAX_SIZE || diff > limits.shingle_diff {
                return Err(refuse(format!(
                    "shingle sizes must satisfy 2 <= min <= max, with max - min (plus 1 with output_unigrams) at most {} (index.max_shingle_diff)",
                    limits.shingle_diff
                )));
            }
        }
        _ => {}
    }
    Ok(())
}
