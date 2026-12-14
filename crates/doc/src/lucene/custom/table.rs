//! OpenSearch's component names and parameters, translated to the Lucene
//! analysis factories lucene-rust ports. Each row names the factory and the
//! parameters it takes; anything not in a row is refused by name.

use lucene_analysis::factory::{JavaArgs, MapResourceLoader};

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
}

impl Resources {
    pub(super) fn loader(&self) -> MapResourceLoader {
        self.files
            .iter()
            .fold(MapResourceLoader::new(), |l, (n, t)| {
                l.with(n, t.as_bytes())
            })
    }

    fn add(&mut self, text: String) -> String {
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

const FILTERS: &[Row] = &[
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
        (Kind::Filter, "stop") => return stop(params, name, resources),
        (Kind::CharFilter, "mapping") => return mapping(params, name, resources),
        _ => {}
    }
    let Some(row) = rows(kind).iter().find(|r| r.os == ty) else {
        return Err(AnalysisError::new(format!(
            "Unknown {label} type [{ty}] for [{name}]: this node does not have it"
        )));
    };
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
        let (P::Plain(lucene) | P::Csv(lucene)) = to;
        args.put(lucene, &values.join(","));
    }
    Ok((row.spi, args))
}

fn only_type(
    params: &Params,
    name: &str,
    allowed: &[&str],
    label: &str,
) -> Result<(), AnalysisError> {
    for key in params.keys() {
        if key != "type" && !allowed.contains(&key.as_str()) {
            return Err(AnalysisError::new(format!(
                "{label} [{name}]: parameter [{key}] is not supported by this node yet"
            )));
        }
    }
    Ok(())
}

/// `stop`: `stopwords` (`_english_`, `_none_` or a list), `ignore_case`.
fn stop(
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["stopwords", "ignore_case"], "token filter")?;
    let mut args = JavaArgs::new();
    if let Some(case) = params.get("ignore_case") {
        args.put("ignoreCase", &case.join(","));
    }
    let words = params.get("stopwords").map(Vec::as_slice);
    match words {
        None | Some([]) => {}
        Some([one]) if one == "_english_" => {}
        Some([one]) if one == "_none_" => {
            args.put("words", &resources.add(String::new()));
            args.put("format", "wordset");
        }
        Some(list) => {
            if list.iter().any(|w| w.starts_with('_') && w.ends_with('_')) {
                return Err(AnalysisError::new(format!(
                    "token filter [{name}]: the named stop word lists other than _english_ and _none_ are not supported by this node yet"
                )));
            }
            let text = list.join("\n");
            args.put("words", &resources.add(text));
            args.put("format", "wordset");
        }
    }
    Ok(("stop", args))
}

/// `mapping`: `mappings` as `a => b` entries, written as Lucene's file.
fn mapping(
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["mappings"], "char filter")?;
    let mut text = String::new();
    for entry in params.get("mappings").into_iter().flatten() {
        let (from, to) = entry.split_once("=>").ok_or_else(|| {
            AnalysisError::new(format!(
                "char filter [{name}]: mapping [{entry}] is not of the form `a => b`"
            ))
        })?;
        let quote = |s: &str| s.trim().replace('\\', "\\\\").replace('"', "\\\"");
        text.push_str(&format!("\"{}\" => \"{}\"\n", quote(from), quote(to)));
    }
    let mut args = JavaArgs::new();
    args.put("mapping", &resources.add(text));
    Ok(("mapping", args))
}
