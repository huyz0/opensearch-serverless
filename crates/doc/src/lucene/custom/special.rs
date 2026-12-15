//! The components whose parameters are not a plain table row: lists written
//! as inline resources and the stemmer's language names.

use lucene_analysis::factory::JavaArgs;

use super::table::Resources;
use super::{AnalysisError, Params};

pub(super) fn only_type(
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
pub(super) fn stop(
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
pub(super) fn mapping(
    params: &Params,
    name: &str,
    resources: &mut Resources,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["mappings"], "char filter")?;
    let mut text = String::new();
    for entry in params.get("mappings").into_iter().flatten() {
        if entry.contains('\\') {
            return Err(AnalysisError::new(format!(
                "char filter [{name}]: mapping [{entry}] has a backslash, which this node does not read yet"
            )));
        }
        let (from, to) = entry.rsplit_once("=>").ok_or_else(|| {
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

/// How a `stemmer` language is built: a factory by name, or the Snowball
/// stemmer of a language.
enum Stem {
    Spi(&'static str),
    Snowball(&'static str),
    Norwegian(&'static str, &'static str),
}

/// `StemmerTokenFilterFactory.create`: each `language` value with the
/// underscores of its spelling removed (OpenSearch also reads `lightEnglish`
/// for `light_english`). `plural_english` and languages the engine has no
/// stemmer for are not built.
const STEMS: &[(&str, Stem)] = &[
    ("arabic", Stem::Spi("arabicStem")),
    ("armenian", Stem::Snowball("Armenian")),
    ("basque", Stem::Snowball("Basque")),
    ("bengali", Stem::Spi("bengaliStem")),
    ("brazilian", Stem::Spi("brazilianStem")),
    ("bulgarian", Stem::Spi("bulgarianStem")),
    ("catalan", Stem::Snowball("Catalan")),
    ("czech", Stem::Spi("czechStem")),
    ("danish", Stem::Snowball("Danish")),
    ("dutch", Stem::Snowball("Dutch")),
    ("english", Stem::Spi("porterStem")),
    ("lightenglish", Stem::Spi("kStem")),
    ("kstem", Stem::Spi("kStem")),
    ("porter", Stem::Spi("porterStem")),
    ("porter2", Stem::Snowball("English")),
    ("minimalenglish", Stem::Spi("englishMinimalStem")),
    ("possessiveenglish", Stem::Spi("englishPossessive")),
    ("estonian", Stem::Snowball("Estonian")),
    ("finnish", Stem::Snowball("Finnish")),
    ("lightfinish", Stem::Spi("finnishLightStem")),
    ("lightfinnish", Stem::Spi("finnishLightStem")),
    ("french", Stem::Snowball("French")),
    ("lightfrench", Stem::Spi("frenchLightStem")),
    ("minimalfrench", Stem::Spi("frenchMinimalStem")),
    ("galician", Stem::Spi("galicianStem")),
    ("minimalgalician", Stem::Spi("galicianMinimalStem")),
    ("german", Stem::Snowball("German")),
    ("german2", Stem::Snowball("German")),
    ("lightgerman", Stem::Spi("germanLightStem")),
    ("minimalgerman", Stem::Spi("germanMinimalStem")),
    ("greek", Stem::Spi("greekStem")),
    ("hindi", Stem::Spi("hindiStem")),
    ("hungarian", Stem::Snowball("Hungarian")),
    ("lighthungarian", Stem::Spi("hungarianLightStem")),
    ("indonesian", Stem::Spi("indonesianStem")),
    ("irish", Stem::Snowball("Irish")),
    ("italian", Stem::Snowball("Italian")),
    ("lightitalian", Stem::Spi("italianLightStem")),
    ("latvian", Stem::Spi("latvianStem")),
    ("lithuanian", Stem::Snowball("Lithuanian")),
    ("norwegian", Stem::Snowball("Norwegian")),
    (
        "lightnorwegian",
        Stem::Norwegian("norwegianLightStem", "nb"),
    ),
    (
        "minimalnorwegian",
        Stem::Norwegian("norwegianMinimalStem", "nb"),
    ),
    ("lightnynorsk", Stem::Norwegian("norwegianLightStem", "nn")),
    (
        "minimalnynorsk",
        Stem::Norwegian("norwegianMinimalStem", "nn"),
    ),
    ("persian", Stem::Spi("persianStem")),
    ("portuguese", Stem::Snowball("Portuguese")),
    ("lightportuguese", Stem::Spi("portugueseLightStem")),
    ("minimalportuguese", Stem::Spi("portugueseMinimalStem")),
    ("portugueserslp", Stem::Spi("portugueseStem")),
    ("romanian", Stem::Snowball("Romanian")),
    ("russian", Stem::Snowball("Russian")),
    ("lightrussian", Stem::Spi("russianLightStem")),
    ("spanish", Stem::Snowball("Spanish")),
    ("lightspanish", Stem::Spi("spanishLightStem")),
    ("sorani", Stem::Spi("soraniStem")),
    ("swedish", Stem::Snowball("Swedish")),
    ("lightswedish", Stem::Spi("swedishLightStem")),
    ("turkish", Stem::Snowball("Turkish")),
];

/// `stemmer`: the language OpenSearch reads from `language` (or `name`),
/// `porter` when neither is given.
pub(super) fn stemmer(
    params: &Params,
    name: &str,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    only_type(params, name, &["language", "name"], "token filter")?;
    let language = params
        .get("language")
        .or_else(|| params.get("name"))
        .and_then(|v| v.first())
        .map_or("porter".to_owned(), |l| l.to_ascii_lowercase());
    let key = language.replace('_', "");
    let mut args = JavaArgs::new();
    let Some((_, stem)) = STEMS.iter().find(|(k, _)| *k == key) else {
        return Err(AnalysisError::new(format!(
            "token filter [{name}]: stemmer language [{language}] is not supported by this node"
        )));
    };
    let spi = match stem {
        Stem::Spi(spi) => spi,
        Stem::Snowball(language) => {
            args.put("language", language);
            "snowballPorter"
        }
        Stem::Norwegian(spi, variant) => {
            args.put("variant", variant);
            spi
        }
    };
    Ok((spi, args))
}

/// What precedes a synonym filter in its analyzer: OpenSearch reads the
/// rules through that chain, which this node reproduces only for a plain
/// tokenizer and `lowercase`.
pub(super) struct Chain<'a> {
    /// The tokenizer's factory name.
    pub tokenizer: &'static str,
    /// Whether the tokenizer takes no parameter beyond its type.
    pub plain_tokenizer: bool,
    /// Whether the analyzer has char filters.
    pub char_filters: bool,
    /// The types of the filters before the synonym filter.
    pub prior: &'a [String],
}

/// The most rules, terms in one rule, and expanded mappings (the sum over
/// rules of terms squared, what `expand` builds) a synonym filter may hold.
const MAX_RULES: usize = 5_000;
const MAX_RULE_TERMS: usize = 64;
const MAX_MAPPINGS: usize = 250_000;

/// A synonym filter's settings, checked without its chain: the parameters
/// it reads, its rules and their size, `expand` and `format`.
pub(super) fn synonym_settings<'p>(
    params: &'p Params,
    name: &str,
) -> Result<&'p [String], AnalysisError> {
    only_type(
        params,
        name,
        &["synonyms", "expand", "format"],
        "token filter",
    )?;
    let refuse = |what: &str| AnalysisError::new(format!("token filter [{name}]: {what}"));
    let rules = params
        .get("synonyms")
        .ok_or_else(|| refuse("synonym requires `synonyms` to be configured"))?;
    if rules.len() > MAX_RULES {
        return Err(refuse(&format!("at most {MAX_RULES} synonym rules")));
    }
    let mut mappings = 0_usize;
    for rule in rules {
        if rule.contains('\n') {
            return Err(refuse("a synonym rule cannot hold a newline"));
        }
        let terms = rule
            .split([',', '='])
            .filter(|t| !t.trim().is_empty())
            .count();
        if terms > MAX_RULE_TERMS {
            return Err(refuse(&format!(
                "a synonym rule holds at most {MAX_RULE_TERMS} terms"
            )));
        }
        mappings = mappings.saturating_add(terms.saturating_mul(terms));
    }
    if mappings > MAX_MAPPINGS {
        return Err(refuse(&format!(
            "the rules expand to over {MAX_MAPPINGS} mappings"
        )));
    }
    if let Some(expand) = params
        .get("expand")
        .filter(|e| !matches!(e.as_slice(), [v] if v == "true" || v == "false"))
    {
        let _ = expand;
        return Err(refuse("[expand] must be true or false"));
    }
    if let Some(format) = params.get("format") {
        let known = matches!(format.as_slice(), [f] if f.eq_ignore_ascii_case("solr") || f.eq_ignore_ascii_case("wordnet"));
        if !known {
            return Err(refuse("[format] must be solr or wordnet"));
        }
    }
    Ok(rules)
}

/// `synonym` and `synonym_graph`: `synonyms` (inline rules), `expand` and
/// `format`, built with the chain they sit in.
pub(super) fn synonym(
    graph: bool,
    params: &Params,
    name: &str,
    resources: &mut Resources,
    chain: &Chain<'_>,
) -> Result<(&'static str, JavaArgs), AnalysisError> {
    let rules = synonym_settings(params, name)?;
    let refuse = |what: &str| AnalysisError::new(format!("token filter [{name}]: {what}"));
    // The prior filters are matched by type alone: `lowercase` takes no
    // parameter this node reads, so a type match is the whole filter.
    if chain.char_filters || !chain.plain_tokenizer || chain.prior.iter().any(|p| p != "lowercase")
    {
        return Err(refuse(
            "this node reads synonym rules only after a tokenizer without parameters and at most the lowercase filter, which is not the analyzer's chain",
        ));
    }
    let mut args = JavaArgs::new();
    args.put("synonyms", &resources.add(rules.join("\n")));
    let class = lucene_analysis::factory::spi::lookup_tokenizer(chain.tokenizer)
        .map_err(|e| refuse(&e.message))?
        .class_name;
    args.put("tokenizerFactory", class);
    if chain.prior.iter().any(|p| p == "lowercase") {
        args.put("ignoreCase", "true");
    }
    if let Some(expand) = params.get("expand").and_then(|v| v.first()) {
        args.put("expand", expand);
    }
    if let Some(format) = params.get("format").and_then(|v| v.first()) {
        args.put("format", &format.to_ascii_lowercase());
    }
    Ok((if graph { "synonymGraph" } else { "synonym" }, args))
}
