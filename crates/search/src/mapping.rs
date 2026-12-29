//! An index's field types, read from the mapping in its descriptor.
//!
//! The shell keeps an index's mapping as a JSON string inside its
//! descriptor (`IndexDescriptor.toXContent`'s `mapping`). This decodes that
//! string with `oss_rest`'s tokenizer and reads each field's `type` and the
//! options that change how it is searched, walking `properties` of objects
//! and multi-fields (`fields`) into dotted names, as `MapperService` names
//! them. Only what a query of the subset needs is kept.

use std::collections::{BTreeMap, BTreeSet};

use oss_rest::json::{Limits, Tokenizer};

use crate::dsl::tokens::{Kind, Parser, Recorder};
use crate::mapping_unescape::Unescape;

/// The most bytes a mapping's decoded text and tokens may take: the
/// descriptor's own limit (`MAX_REGISTER_BYTES`) twice over.
pub const MAX_MAPPING_BYTES: usize = 8 << 20;

/// The most fields a mapping may hold: the most `index.mapping.total_fields.limit`
/// lets an index set (its writer admitted the mapping under the index's own limit).
pub const MAX_FIELDS: usize = oss_doc::mapping::limits::TOTAL_FIELDS_CEILING;

/// One field: its type and whether it is indexed and has doc values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The type.
    pub ty: FieldType,
    /// The pin a `text` field is analysed with, when the index pins one
    /// ([ADR 0053](../../../docs/adr/0053-the-analyzer-extension-point.md));
    /// none for the standard analyzer.
    pub analyzer: Option<String>,
    /// The analyzer that reads an unquoted query when it is not
    /// [`Self::analyzer`] (the one that indexed the field): the field's
    /// `search_analyzer`, `standard` for the standard one. [`Self::analyzer`]
    /// stays the index-time analyzer, so a path that needs it, such as
    /// highlighting, still refuses a field that names one.
    pub search_analyzer: Option<String>,
    /// The analyzer of a quoted (phrase) text when it is not the unquoted
    /// one: the field's `search_quote_analyzer`, `standard` for the standard one.
    pub quote_analyzer: Option<String>,
    /// The normalizer a `keyword` field names, one the index defines: the
    /// field is otherwise unsupported, and only the queries that normalise a
    /// value read it.
    pub normalizer: Option<String>,
    /// `index`, true by default.
    pub indexed: bool,
    /// `doc_values`, true by default.
    pub doc_values: bool,
    /// A `knn_vector` field's `dimension` and space; its type is unsupported
    /// for every query but `knn`.
    pub knn: Option<KnnField>,
    /// A `rank_feature` field's `positive_score_impact`; its type is
    /// unsupported for every query but `rank_feature` and `exists`.
    pub rank_feature: Option<bool>,
    /// What the `fields` API reads of the field.
    pub fetch: Fetch,
}

impl Field {
    /// Whether a query is read by an analyzer other than the one that indexed
    /// the field, which a path analysing with [`Self::analyzer`] does not do.
    pub fn diverges(&self) -> bool {
        self.search_analyzer.is_some() || self.quote_analyzer.is_some()
    }
}

/// What the `fields` API needs of a field: where its values sit in `_source`
/// and the options that change what is returned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetch {
    /// The full name of the field a multi-field is read from; none for a
    /// field that reads its own path.
    pub parent: Option<String>,
    /// `ignore_above`: a keyword longer than this many UTF-16 units is not returned.
    pub ignore_above: Option<i64>,
    /// A `wildcard` field's `lowercase` normalizer: its values are stored lower-cased and a pattern is lower-cased before it is matched.
    pub lowercase: bool,
    /// An option the `fields` API does not serve (`null_value`, `ignore_malformed`).
    pub unserved: Option<&'static str>,
    /// `store: true`: the field's value is also kept as a stored field.
    pub stored: bool,
    /// `ignore_z_value: false`: a point with a z value is refused, not read.
    pub strict_z: bool,
    /// `ignore_malformed: true`.
    pub ignore_malformed: bool,
    /// A date field's `format` when it holds a pattern.
    pub date_format: Option<std::sync::Arc<crate::mapping_dates::DateFormats>>,
}

pub use crate::mapping_types::{Engine, FieldType, Join, KnnField, Space};

/// An index's fields by full name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mapping {
    fields: BTreeMap<String, Field>,
    routing_required: bool,
    exact_knn: bool,
    /// The full paths of the `nested` objects.
    nested: BTreeSet<String>,
    /// The fields some `copy_to` names, whose source paths include the copying fields'.
    copy_targets: BTreeSet<String>,
    /// The full paths of the object fields (those with sub-fields and no type), nested ones included.
    objects: BTreeSet<String>,
    /// The model each `knn_vector` field names (`model_id`), by full field name.
    models: BTreeMap<String, String>,
    /// The `join` field, of which a mapping has at most one.
    join: Option<Join>,
    /// Each field alias's name and the path it names.
    pub(crate) aliases: BTreeMap<String, String>,
    /// The date fields whose `format` is a pattern.
    pub(crate) pattern_dates: BTreeSet<String>,
}

pub use crate::mapping_error::MappingError;

#[path = "mapping_field.rs"]
mod field;

impl Mapping {
    /// Reads the mapping from its escaped form in a descriptor.
    pub fn from_escaped(escaped: &[u8]) -> Result<Self, MappingError> {
        Self::from_json(&Self::unescape(escaped)?)
    }

    /// The JSON source of a mapping in its escaped form in a descriptor.
    pub fn unescape(escaped: &[u8]) -> Result<String, MappingError> {
        let mut tokenizer = Tokenizer::new(Limits::default());
        let mut sink = Unescape {
            // ALLOC: the decoded mapping, at most MAX_MAPPING_BYTES; once per index opened.
            text: String::with_capacity(escaped.len()),
        };
        tokenizer.feed(b"\"", &mut sink)?;
        tokenizer.feed(escaped, &mut sink)?;
        tokenizer.feed(b"\"", &mut sink)?;
        tokenizer.finish(&mut sink)?;
        Ok(sink.text)
    }

    /// Reads a mapping's JSON source.
    pub fn from_json(json: &str) -> Result<Self, MappingError> {
        Self::from_json_pinned(json, &[])
    }

    /// Reads a mapping's JSON source for an index whose settings pin the
    /// analyzers `pins`: a `text` field that names one is searched with it,
    /// and any other analyzer leaves the field unsupported.
    pub fn from_json_pinned(json: &str, pins: &[String]) -> Result<Self, MappingError> {
        Self::parse(json, pins, false)
    }

    pub(crate) fn parse(
        json: &str,
        pins: &[String],
        exact_knn: bool,
    ) -> Result<Self, MappingError> {
        let mut rec = Recorder::new(MAX_MAPPING_BYTES);
        let mut tokenizer = Tokenizer::new(Limits::default());
        tokenizer.feed(json.as_bytes(), &mut rec)?;
        tokenizer.finish(&mut rec)?;
        let mut mapping = Mapping {
            exact_knn,
            ..Mapping::default()
        };
        let mut p = rec.parser();
        if p.next_token() != Some(Kind::StartObject) {
            return Err(MappingError("not an object".into()));
        }
        // `{"_doc": {...}}`, the typed form, holds the mapping one level down.
        let mut probe = p.clone();
        if probe.next_token() == Some(Kind::FieldName) && probe.text() == "_doc" {
            p.next_token();
            p.next_token();
        }
        mapping.object(&mut p, "", pins)?;
        Ok(mapping)
    }

    /// Whether its vector fields are searched exactly, never through a graph.
    pub fn exact_knn(&self) -> bool {
        self.exact_knn
    }

    /// Whether single-document operations need an explicit routing value.
    pub fn routing_required(&self) -> bool {
        self.routing_required
    }

    /// The `join` field, when the mapping has one.
    pub fn join(&self) -> Option<&Join> {
        self.join.as_ref()
    }

    /// The field named `name`.
    pub fn get(&self, name: &str) -> Option<&Field> {
        self.fields.get(name)
    }

    /// The model the `knn_vector` field `name` names, when it names one.
    pub fn model_of(&self, name: &str) -> Option<&str> {
        self.models.get(name).map(String::as_str)
    }

    /// The ids of the models its `knn_vector` fields name.
    pub fn model_ids(&self) -> impl Iterator<Item = &str> {
        self.models.values().map(String::as_str)
    }

    /// Minimum bytes of a vector plus its eight-byte slot table entry in `.ivv`.
    /// A model's dimension can be absent from the mapping. The smallest encoded
    /// vector component uses one byte.
    pub fn min_ivf_slot_bytes(&self) -> usize {
        let dimension = if self.models.is_empty() {
            self.fields
                .values()
                .filter_map(|field| field.knn)
                .filter(|field| field.engine == Engine::Extended && !field.disk_hnsw)
                .map(|field| usize::try_from(field.dimension).unwrap_or(usize::MAX))
                .min()
                .unwrap_or(1)
                .max(1)
        } else {
            1
        };
        dimension.saturating_add(8)
    }

    /// Whether `path` is an object field, `nested` or not.
    pub fn is_object(&self, path: &str) -> bool {
        self.objects.contains(path)
    }

    /// Whether a `copy_to` names the field `name`.
    pub fn is_copy_target(&self, name: &str) -> bool {
        self.copy_targets.contains(name)
    }

    /// Every field alias and the path it names.
    pub fn alias_targets(&self) -> impl Iterator<Item = (&str, &str)> {
        self.aliases.iter().map(|(a, t)| (a.as_str(), t.as_str()))
    }

    /// Every field some `copy_to` names.
    pub fn copy_target_names(&self) -> impl Iterator<Item = &str> {
        self.copy_targets.iter().map(String::as_str)
    }

    /// Whether `path` is a `nested` object.
    pub fn is_nested(&self, path: &str) -> bool {
        self.nested.contains(path)
    }

    /// Whether the index has any `nested` object, which makes every search
    /// skip the nested documents.
    pub fn has_nested(&self) -> bool {
        !self.nested.is_empty()
    }

    /// The nearest `nested` object that holds the nested object `path`
    /// (`ObjectMapper.nested().getParentObjectMapper`), none for a top-level one.
    pub fn nested_parent(&self, path: &str) -> Option<&str> {
        self.nested
            .iter()
            .filter(|n| {
                path.strip_prefix(n.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
            })
            .max_by_key(|n| n.len())
            .map(String::as_str)
    }

    /// Every field's name, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.fields.keys().map(String::as_str)
    }

    /// How many fields there are.
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Whether it maps nothing, neither a field nor an object.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.objects.is_empty()
    }

    /// The body of a mapping or object field: on its start, reads to its end.
    fn object(
        &mut self,
        p: &mut Parser<'_>,
        prefix: &str,
        pins: &[String],
    ) -> Result<(), MappingError> {
        while let Some(Kind::FieldName) = p.next_token() {
            let key = p.text();
            p.next_token();
            if key == "properties" && p.current_token() == Some(Kind::StartObject) {
                self.properties(p, (prefix, None), pins)?;
            } else if key == "_routing" && p.current_token() == Some(Kind::StartObject) {
                while let Some(Kind::FieldName) = p.next_token() {
                    let required = p.text() == "required";
                    p.next_token();
                    if required {
                        self.routing_required = p.text() == "true";
                    }
                    p.skip_children();
                }
            } else {
                p.skip_children();
            }
        }
        Ok(())
    }

    /// `properties`: on its start, reads to its end.
    fn properties(
        &mut self,
        p: &mut Parser<'_>,
        (prefix, multi_of): (&str, Option<&str>),
        pins: &[String],
    ) -> Result<(), MappingError> {
        while let Some(Kind::FieldName) = p.next_token() {
            // ALLOC: one full name a field, at most MAX_FIELDS.
            let name = format!("{prefix}{}", p.text());
            if p.next_token() != Some(Kind::StartObject) {
                // ALLOC: error path; one message.
                return Err(MappingError(format!("field [{name}] is not an object")));
            }
            self.field(p, (&name, multi_of), pins)?;
        }
        Ok(())
    }

    /// A `copy_to`'s targets: on its value, reads to its end.
    fn copy_to(&mut self, p: &mut Parser<'_>) {
        match p.current_token() {
            // ALLOC: one name a target, bounded by the recorded mapping.
            Some(Kind::String) => {
                self.copy_targets.insert(p.text().to_owned());
            }
            Some(Kind::StartArray) => {
                while p.next_token() == Some(Kind::String) {
                    // ALLOC: as above.
                    self.copy_targets.insert(p.text().to_owned());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "mapping_tests.rs"]
mod tests;
