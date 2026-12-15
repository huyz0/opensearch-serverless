//! The parts of one analyzer, one stage at a time: what `_analyze`'s `explain`
//! shows of a custom analyzer, each char filter's text and each token
//! filter's tokens.
//!
//! A stage is the analyzer's own settings cut short and built by the same
//! resolver, so a stage can differ from the whole only by the parts left out.

use lucene_analysis::Analyzer;

use super::{AnalysisError, Component, PREFIX, Registry, inline};

/// The tokenizer a char filter's stage reads its text through: one token holding the text.
const TEXT_TOKENIZER: &str = "_explain_text";

/// Token filter types that add a keyword attribute to the stream, which stock's
/// explain lists beside the other attributes of a token.
const KEYWORD_AWARE: &[&str] = &[
    "keyword_marker",
    "stemmer",
    "snowball",
    "porter_stem",
    "kstem",
    "word_delimiter",
    "word_delimiter_graph",
];

/// One char filter, tokenizer or token filter of an analyzer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The name `explain` shows: the name the analyzer lists, or
    /// `_anonymous_<kind>` for one an `_analyze` request defines inline.
    pub name: String,
    /// The type it is built as.
    pub ty: String,
}

/// An analyzer's parts, and the means to build it up to any of them.
pub struct Staged {
    settings: Vec<(String, Vec<String>)>,
    name: String,
    /// The char filters, in the order they run.
    pub char_filters: Vec<Part>,
    /// The tokenizer.
    pub tokenizer: Part,
    /// The token filters, in the order they run.
    pub filters: Vec<Part>,
}

impl Registry {
    /// The parts of the custom analyzer named `name`, when the index defines it.
    #[must_use]
    pub fn staged(&self, name: &str) -> Option<Staged> {
        self.analyzers.contains_key(name).then_some(())?;
        Staged::of(&self.settings, name)
    }
}

impl Registry {
    /// The parts of the keyword normalizer named `name`, when the index
    /// defines it: OpenSearch builds one as a custom analyzer whose tokenizer
    /// is `keyword`, so its stages read as an analyzer's do.
    #[must_use]
    pub fn staged_normalizer(&self, name: &str) -> Option<Staged> {
        self.normalizers.contains_key(name).then_some(())?;
        let own = format!("{PREFIX}normalizer.{name}.");
        let head = format!("{PREFIX}analyzer.{NORMALIZER_STAGE}.");
        let mut settings: Vec<(String, Vec<String>)> = self
            .settings
            .iter()
            .filter(|(k, _)| {
                !k.starts_with(&format!("{PREFIX}analyzer."))
                    && !k.starts_with(&format!("{PREFIX}normalizer."))
            })
            .cloned()
            .collect();
        settings.extend(self.settings.iter().filter_map(|(k, v)| {
            let key = k.strip_prefix(&own)?;
            matches!(key, "char_filter" | "filter").then(|| (format!("{head}{key}"), v.clone()))
        }));
        settings.push((format!("{head}tokenizer"), vec!["keyword".to_owned()]));
        Staged::of(&settings, NORMALIZER_STAGE)
    }
}

/// The analyzer name a normalizer's stages are built under.
const NORMALIZER_STAGE: &str = "_explain_normalizer";

/// The parts of the analyzer an `_analyze` request describes inline.
///
/// # Errors
///
/// As [`inline::analyzer`](super::inline_analyzer): a missing tokenizer, too
/// many components, or a component the resolver does not know.
pub fn staged_inline(
    tokenizer: Option<&Component>,
    char_filters: &[Component],
    filters: &[Component],
) -> Result<Staged, AnalysisError> {
    let settings = inline::settings(tokenizer, char_filters, filters)?;
    // The whole is built once so that a bad component is refused as it is for any request.
    Registry::from_settings(&settings)?;
    Staged::of(&settings, inline::NAME)
        .ok_or_else(|| AnalysisError::new("the inline analyzer has no parts"))
}

impl Staged {
    fn of(all: &[(String, Vec<String>)], name: &str) -> Option<Self> {
        let head = format!("{PREFIX}analyzer.{name}.");
        let own = format!("{PREFIX}analyzer.");
        let settings: Vec<(String, Vec<String>)> = all
            .iter()
            .filter(|(k, _)| {
                (!k.starts_with(&own) || k.starts_with(&head))
                    && !k.starts_with(&format!("{PREFIX}normalizer."))
            })
            .cloned()
            .collect();
        let list = |key: &str| -> Vec<String> {
            settings
                .iter()
                .find(|(k, _)| *k == format!("{head}{key}"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let part = |kind: &str, anonymous: &str, n: &str| {
            let ty = settings
                .iter()
                .find(|(k, _)| *k == format!("{PREFIX}{kind}.{n}.type"))
                .and_then(|(_, v)| v.first().cloned())
                .unwrap_or_else(|| n.to_owned());
            let shown = if n.starts_with("_inline_") {
                anonymous.to_owned()
            } else {
                n.to_owned()
            };
            Part { name: shown, ty }
        };
        let tokenizer = list("tokenizer").into_iter().next()?;
        // ALLOC: one part a component of the analyzer, at most the settings bound.
        let char_filters = list("char_filter")
            .iter()
            .map(|n| part("char_filter", "_anonymous_charfilter", n))
            .collect();
        // ALLOC: one part a component of the analyzer, at most the settings bound.
        let filters = list("filter")
            .iter()
            .map(|n| part("filter", "_anonymous_tokenfilter", n))
            .collect();
        Some(Self {
            tokenizer: part("tokenizer", "_anonymous_tokenizer", &tokenizer),
            char_filters,
            filters,
            settings,
            name: name.to_owned(),
        })
    }

    /// An analyzer whose one token is the text after the first `chars` char filters.
    ///
    /// # Errors
    ///
    /// The resolver's, which cannot fail for a prefix of an analyzer that built.
    pub fn text_after(&self, chars: usize) -> Result<Analyzer, AnalysisError> {
        self.cut(None, chars, 0)
    }

    /// The analyzer with every char filter, the tokenizer and the first
    /// `filters` token filters.
    ///
    /// # Errors
    ///
    /// The resolver's, which cannot fail for a prefix of an analyzer that built.
    pub fn tokens_after(&self, filters: usize) -> Result<Analyzer, AnalysisError> {
        self.cut(
            Some(self.tokenizer_name()),
            self.char_filters.len(),
            filters,
        )
    }

    /// Whether a token of the stage after `filters` token filters carries a keyword attribute.
    #[must_use]
    pub fn marks_keywords(&self, filters: usize) -> bool {
        self.filters
            .iter()
            .take(filters)
            .any(|f| KEYWORD_AWARE.contains(&f.ty.as_str()))
    }

    fn tokenizer_name(&self) -> String {
        let key = format!("{PREFIX}analyzer.{}.tokenizer", self.name);
        self.settings
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.first().cloned())
            .unwrap_or_default()
    }

    fn cut(
        &self,
        tokenizer: Option<String>,
        chars: usize,
        filters: usize,
    ) -> Result<Analyzer, AnalysisError> {
        let head = format!("{PREFIX}analyzer.{}.", self.name);
        let list = |key: &str, keep: usize| -> Vec<String> {
            self.settings
                .iter()
                .find(|(k, _)| *k == format!("{head}{key}"))
                .map(|(_, v)| v.iter().take(keep).cloned().collect())
                .unwrap_or_default()
        };
        let chars = list("char_filter", chars);
        let filters = list("filter", filters);
        let mut settings: Vec<(String, Vec<String>)> = self
            .settings
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.strip_prefix(&head),
                    Some("tokenizer" | "char_filter" | "filter")
                )
            })
            .cloned()
            .collect();
        let tokenizer = tokenizer.unwrap_or_else(|| {
            settings.push((
                format!("{PREFIX}tokenizer.{TEXT_TOKENIZER}.type"),
                vec!["keyword".to_owned()],
            ));
            TEXT_TOKENIZER.to_owned()
        });
        settings.push((format!("{head}tokenizer"), vec![tokenizer]));
        if !chars.is_empty() {
            settings.push((format!("{head}char_filter"), chars));
        }
        if !filters.is_empty() {
            settings.push((format!("{head}filter"), filters));
        }
        Registry::from_settings(&settings)?
            .take(&self.name)
            .ok_or_else(|| AnalysisError::new("a stage of the analyzer was not built"))
    }
}
