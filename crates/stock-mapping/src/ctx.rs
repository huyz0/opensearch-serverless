//! What a mapping's parse and checks read from its index: the settings
//! `IndexSettings` and `MapperService` give the type parsers (defaults,
//! limits) and the names `IndexAnalyzers` and `SimilarityService` resolve.

use std::collections::BTreeSet;

use crate::error::{Failure, Result};

/// The analyzers every 3.10.0 index has: the core's prebuilt ones and the
/// `analysis-common` module's, as `IndexAnalyzers.getAnalyzers()` lists
/// them for an index with no analysis settings.
const BUILT_IN_ANALYZERS: &[&str] = &[
    "arabic",
    "armenian",
    "basque",
    "bengali",
    "brazilian",
    "bulgarian",
    "catalan",
    "chinese",
    "cjk",
    "classic",
    "czech",
    "danish",
    "default",
    "dutch",
    "english",
    "estonian",
    "fingerprint",
    "finnish",
    "french",
    "galician",
    "german",
    "greek",
    "hindi",
    "hungarian",
    "indonesian",
    "irish",
    "italian",
    "keyword",
    "latvian",
    "lithuanian",
    "norwegian",
    "pattern",
    "persian",
    "portuguese",
    "romanian",
    "russian",
    "simple",
    "snowball",
    "sorani",
    "spanish",
    "standard",
    "stop",
    "swedish",
    "thai",
    "turkish",
    "whitespace",
];

/// The normalizers every 3.10.0 index has (`analysis-common`'s prebuilt one).
const BUILT_IN_NORMALIZERS: &[&str] = &["lowercase"];

/// `SimilarityService`'s similarities every index has.
const BUILT_IN_SIMILARITIES: &[&str] = &["BM25", "boolean"];

/// An index's mapping limits (`MapperService`'s settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// `index.mapping.total_fields.limit`.
    pub total_fields: i64,
    /// `index.mapping.depth.limit`.
    pub depth: i64,
    /// `index.mapping.nested_fields.limit`.
    pub nested_fields: i64,
    /// `index.mapping.field_name_length.limit`.
    pub field_name_length: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            total_fields: 1000,
            depth: 20,
            nested_fields: 50,
            field_name_length: 50_000,
        }
    }
}

/// What the parsers and checks read of one index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexContext {
    /// The index's name, for messages.
    pub index: String,
    /// The mapping limits.
    pub limits: Limits,
    /// `index.mapping.ignore_malformed`.
    pub ignore_malformed: bool,
    /// `index.mapping.coerce` as numbers read it.
    pub coerce: bool,
    /// The analyzers an `analyzer` parameter may name.
    analyzers: BTreeSet<String>,
    /// Custom analyzers that may only run at search time.
    search_only: BTreeSet<String>,
    /// The normalizers a `normalizer` parameter may name.
    normalizers: BTreeSet<String>,
    /// The similarities a `similarity` parameter may name.
    similarities: BTreeSet<String>,
    /// `index.routing_partition_size` above one.
    pub partitioned: bool,
    /// `index.sort.field`, when the index is sorted.
    pub sort_fields: Vec<String>,
    /// `index.version.created` is before 3.2.0, when an index sort may
    /// not have nested fields at all.
    pub created_before_3_2: bool,
}

/// The bit `Version` ids carry on the wire and in settings since 3.0.
const VERSION_MASK: i64 = 0x0800_0000;

/// `Version.V_3_2_0`'s id, unmasked.
const V_3_2_0: i64 = 3_020_099;

impl IndexContext {
    /// Reads the context from an index's flat settings, as `(key, value)`
    /// pairs; a list setting comes as its items under `key.0`, `key.1`
    /// or as one value.
    ///
    /// # Errors
    ///
    /// A refusal for a setting that changes how mappings parse and that this
    /// port does not follow (derived source, a pluggable data format).
    pub fn from_settings<'a>(
        index: &str,
        settings: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self> {
        let mut ctx = Self {
            // ALLOC: the index name.
            index: index.to_owned(),
            limits: Limits::default(),
            ignore_malformed: false,
            coerce: true,
            analyzers: BUILT_IN_ANALYZERS.iter().map(|s| (*s).to_owned()).collect(),
            search_only: BTreeSet::new(),
            normalizers: BUILT_IN_NORMALIZERS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            similarities: BUILT_IN_SIMILARITIES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            partitioned: false,
            sort_fields: Vec::new(),
            created_before_3_2: false,
        };
        // ALLOC: the filters marked updateable, at most the index's settings.
        let mut updateable_filters = BTreeSet::new();
        // ALLOC: each custom analyzer's filters, at most the index's settings.
        let mut analyzer_filters: Vec<(String, String)> = Vec::new();
        for (key, value) in settings {
            ctx.read(key, value, &mut updateable_filters, &mut analyzer_filters)?;
        }
        for (analyzer, filter) in analyzer_filters {
            if updateable_filters.contains(&filter) {
                ctx.search_only.insert(analyzer);
            }
        }
        Ok(ctx)
    }

    fn read(
        &mut self,
        key: &str,
        value: &str,
        updateable_filters: &mut BTreeSet<String>,
        analyzer_filters: &mut Vec<(String, String)>,
    ) -> Result<()> {
        let long = |v: &str| {
            v.parse::<i64>()
                .map_err(|_| Failure::unsupported(format_args!("the setting [{key}] of [{v}]")))
        };
        match key {
            "index.mapping.total_fields.limit" => self.limits.total_fields = long(value)?,
            "index.mapping.depth.limit" => self.limits.depth = long(value)?,
            "index.mapping.nested_fields.limit" => self.limits.nested_fields = long(value)?,
            "index.mapping.field_name_length.limit" => self.limits.field_name_length = long(value)?,
            "index.mapping.ignore_malformed" => self.ignore_malformed = value == "true",
            "index.mapping.coerce" => self.coerce = value != "false",
            "index.routing_partition_size" => self.partitioned = long(value)? > 1,
            "index.version.created" => {
                let id = long(value)?;
                let id = if id & VERSION_MASK == 0 {
                    id
                } else {
                    id ^ VERSION_MASK
                };
                self.created_before_3_2 = id < V_3_2_0;
            }
            "index.derived_source.enabled" | "index.pluggable.dataformat.enabled"
                if value == "true" =>
            {
                return Err(Failure::unsupported(format_args!("the setting [{key}]")));
            }
            _ if key == "index.sort.field" || key.starts_with("index.sort.field.") => {
                // ALLOC: one sort field name.
                self.sort_fields.push(value.to_owned());
            }
            _ => self.read_analysis(key, value, updateable_filters, analyzer_filters),
        }
        Ok(())
    }

    fn read_analysis(
        &mut self,
        key: &str,
        value: &str,
        updateable_filters: &mut BTreeSet<String>,
        analyzer_filters: &mut Vec<(String, String)>,
    ) {
        if let Some(rest) = key.strip_prefix("index.analysis.analyzer.") {
            let (name, param) = rest.split_once('.').unwrap_or((rest, ""));
            // ALLOC: one analyzer name.
            self.analyzers.insert(name.to_owned());
            if param == "filter" || param.starts_with("filter.") {
                // ALLOC: one analyzer and filter name.
                analyzer_filters.push((name.to_owned(), value.to_owned()));
            }
        } else if let Some(rest) = key.strip_prefix("index.analysis.normalizer.") {
            let name = rest.split_once('.').map_or(rest, |(n, _)| n);
            // ALLOC: one normalizer name.
            self.normalizers.insert(name.to_owned());
        } else if let Some(rest) = key.strip_prefix("index.similarity.") {
            let name = rest.split_once('.').map_or(rest, |(n, _)| n);
            // ALLOC: one similarity name.
            self.similarities.insert(name.to_owned());
        } else if let Some(name) = key
            .strip_prefix("index.analysis.filter.")
            .and_then(|rest| rest.strip_suffix(".updateable"))
            .filter(|_| value == "true")
        {
            // ALLOC: one filter name.
            updateable_filters.insert(name.to_owned());
        }
    }

    /// Whether `name` is an analyzer of this index.
    pub(crate) fn has_analyzer(&self, name: &str) -> bool {
        self.analyzers.contains(name)
    }

    /// Whether the analyzer `name` may only run at search time.
    pub(crate) fn search_only(&self, name: &str) -> bool {
        self.search_only.contains(name)
    }

    /// Whether `name` is a normalizer of this index.
    pub(crate) fn has_normalizer(&self, name: &str) -> bool {
        self.normalizers.contains(name)
    }

    /// Whether `name` is a similarity of this index.
    pub(crate) fn has_similarity(&self, name: &str) -> bool {
        self.similarities.contains(name)
    }

    /// The default search analyzer's name: `default_search` when the index
    /// defines one, else `None` (the index analyzer).
    pub(crate) fn default_search(&self) -> Option<&'static str> {
        self.analyzers
            .contains("default_search")
            .then_some("default_search")
    }

    /// The default search quote analyzer: `default_search_quoted` when the
    /// index defines one, else `None` (the search analyzer).
    pub(crate) fn default_search_quoted(&self) -> Option<&'static str> {
        self.analyzers
            .contains("default_search_quoted")
            .then_some("default_search_quoted")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(pairs: &[(&str, &str)]) -> Result<IndexContext> {
        IndexContext::from_settings("idx", pairs.iter().copied())
    }

    #[test]
    fn defaults_hold_without_settings() {
        let c = ctx(&[]).unwrap();
        assert_eq!(c.limits, Limits::default());
        assert!(!c.ignore_malformed);
        assert!(c.coerce);
        assert!(c.has_analyzer("standard") && c.has_analyzer("default"));
        assert!(!c.has_analyzer("my"));
        assert!(c.has_normalizer("lowercase") && !c.has_normalizer("my"));
        assert!(c.has_similarity("BM25") && !c.has_similarity("DFR"));
        assert_eq!(c.default_search(), None);
        assert_eq!(c.default_search_quoted(), None);
        assert!(!c.partitioned);
    }

    #[test]
    fn settings_change_limits_defaults_and_names() {
        let c = ctx(&[
            ("index.mapping.total_fields.limit", "5"),
            ("index.mapping.depth.limit", "3"),
            ("index.mapping.nested_fields.limit", "1"),
            ("index.mapping.field_name_length.limit", "9"),
            ("index.mapping.ignore_malformed", "true"),
            ("index.mapping.coerce", "false"),
            ("index.routing_partition_size", "2"),
            ("index.sort.field", "a"),
            ("index.analysis.analyzer.my.type", "custom"),
            ("index.analysis.analyzer.my.filter.0", "syn"),
            ("index.analysis.analyzer.default_search.type", "standard"),
            (
                "index.analysis.analyzer.default_search_quoted.type",
                "standard",
            ),
            ("index.analysis.filter.syn.updateable", "true"),
            ("index.analysis.normalizer.norm.type", "custom"),
            ("index.similarity.sim.type", "DFR"),
        ])
        .unwrap();
        assert_eq!(
            c.limits,
            Limits {
                total_fields: 5,
                depth: 3,
                nested_fields: 1,
                field_name_length: 9
            }
        );
        assert!(c.ignore_malformed && !c.coerce && c.partitioned);
        assert_eq!(c.sort_fields, ["a"]);
        assert!(c.has_analyzer("my") && c.search_only("my") && !c.search_only("standard"));
        assert_eq!(c.default_search(), Some("default_search"));
        assert_eq!(c.default_search_quoted(), Some("default_search_quoted"));
        assert!(c.has_normalizer("norm") && c.has_similarity("sim"));
    }

    #[test]
    fn settings_this_port_does_not_follow_are_refused() {
        assert!(ctx(&[("index.derived_source.enabled", "true")]).is_err());
        assert!(ctx(&[("index.derived_source.enabled", "false")]).is_ok());
        assert!(ctx(&[("index.mapping.total_fields.limit", "x")]).is_err());
    }
}
