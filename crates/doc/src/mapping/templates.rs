//! Dynamic templates: the `dynamic_templates` a mapping lists, which choose
//! the mapping of a field a document adds (`DynamicTemplate`,
//! `RootObjectMapper.findTemplateBuilder`).

use super::error::MappingError;
use super::field::{Leaf, resolve_type};
use super::json::Json;
use super::types::FieldType;

/// The kind of value that adds a field (`XContentFieldType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynType {
    /// A JSON object, or an array.
    Object,
    /// A string.
    String,
    /// An integral number.
    Long,
    /// A number with a fraction.
    Double,
    /// `true` or `false`.
    Boolean,
    /// A string a date format reads.
    Date,
}

impl DynType {
    /// The name `match_mapping_type` and `{dynamic_type}` use.
    pub fn name(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::String => "string",
            Self::Long => "long",
            Self::Double => "double",
            Self::Boolean => "boolean",
            Self::Date => "date",
        }
    }

    /// The mapping type `{dynamic_type}` stands for.
    fn default_mapping(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::String => "text",
            Self::Long => "long",
            Self::Double => "float",
            Self::Boolean => "boolean",
            Self::Date => "date",
        }
    }
}

/// One entry of `dynamic_templates`.
#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    name: String,
    path_match: Vec<String>,
    path_unmatch: Vec<String>,
    matches: Vec<String>,
    unmatch: Vec<String>,
    match_type: Option<String>,
    unmatch_type: Option<String>,
    /// The members as written, so the mapping reads back as it was given.
    source: Vec<(String, Json)>,
    mapping: Vec<(String, Json)>,
}

/// The patterns a condition holds: one string, or a list of them.
fn patterns(key: &str, value: &Json) -> Result<Vec<String>, MappingError> {
    match value {
        // ALLOC: mapping parse path; one pattern, bounded by the mapping text.
        Json::Str(s) => Ok(vec![s.clone()]),
        Json::Arr(items) => items
            .iter()
            .map(|i| match i {
                // ALLOC: mapping parse path; one pattern, bounded by the mapping text.
                Json::Str(s) => Ok(s.clone()),
                // ALLOC: error path; one message.
                _ => Err(MappingError::mapper_parsing(&format!(
                    "Dynamic template syntax error. [{key}] must be a string or an array of strings"
                ))),
            })
            // ALLOC: mapping parse path; one pattern an item, bounded by the mapping text.
            .collect(),
        // ALLOC: error path; one message.
        _ => Err(MappingError::mapper_parsing(&format!(
            "Dynamic template syntax error. [{key}] must be a string or an array of strings"
        ))),
    }
}

impl Template {
    pub(super) fn selects_native_ann(&self) -> bool {
        selects_native_ann(&self.mapping)
    }

    pub(super) fn selects_faiss_hnsw(&self) -> bool {
        super::knn_admission::template_selects(&self.mapping)
    }

    pub(super) fn equivalent_with_reservation(
        &self,
        other: &Self,
        reserve: &mut dyn FnMut(usize) -> Result<(), MappingError>,
    ) -> Result<bool, MappingError> {
        if self == other {
            return Ok(true);
        }
        if self.name != other.name || self.source.len() != other.source.len() {
            return Ok(false);
        }
        let bytes = super::knn_template_compare::comparison_bytes(&self.source)
            .saturating_add(super::knn_template_compare::comparison_bytes(&other.source));
        reserve(bytes)?;
        Ok(super::knn_template_compare::equivalent(
            &self.source,
            &other.source,
        ))
    }

    pub(super) fn check_knn_encoder(&self) -> Result<(), MappingError> {
        super::knn_encoder::check_template(&self.name, &self.mapping)
    }

    /// Reads one `{"name": {...}}` entry of the list.
    ///
    /// # Errors
    ///
    /// A malformed entry, or one that uses what this writer does not serve
    /// ([`MappingError::unsupported`]).
    pub fn parse(entry: &Json) -> Result<Self, MappingError> {
        let bad = || {
            MappingError::mapper_parsing(
                "Dynamic template syntax error. An array of named objects is expected.",
            )
        };
        let Json::Obj(named) = entry else {
            return Err(bad());
        };
        let [(name, Json::Obj(source))] = named.as_slice() else {
            return Err(bad());
        };
        let mut t = Template {
            // ALLOC: mapping parse path; one name a template.
            name: name.clone(),
            path_match: Vec::new(),
            path_unmatch: Vec::new(),
            matches: Vec::new(),
            unmatch: Vec::new(),
            match_type: None,
            unmatch_type: None,
            // ALLOC: mapping parse path; the template as written.
            source: source.clone(),
            mapping: Vec::new(),
        };
        for (key, value) in source {
            match key.as_str() {
                "path_match" => t.path_match = patterns(key, value)?,
                "path_unmatch" => t.path_unmatch = patterns(key, value)?,
                "match" => t.matches = patterns(key, value)?,
                "unmatch" => t.unmatch = patterns(key, value)?,
                "match_mapping_type" => t.match_type = patterns(key, value)?.into_iter().next(),
                "unmatch_mapping_type" => t.unmatch_type = patterns(key, value)?.into_iter().next(),
                "match_pattern" => {
                    if value != &Json::Str("simple".into()) {
                        return Err(MappingError::unsupported(&format!(
                            "dynamic template [{name}] with a [match_pattern] other than simple"
                        )));
                    }
                }
                "mapping" => {
                    let Json::Obj(m) = value else {
                        return Err(bad());
                    };
                    // ALLOC: mapping parse path; the mapping as written.
                    t.mapping = m.clone();
                }
                _ => {
                    return Err(MappingError::unsupported(&format!(
                        "dynamic template [{name}] with [{key}]"
                    )));
                }
            }
        }
        if t.mapping.is_empty() {
            return Err(MappingError::unsupported(&format!(
                "dynamic template [{name}] without a mapping"
            )));
        }
        Ok(t)
    }

    /// The analyzer and normalizer names the template's mapping gives its
    /// fields, as written; a name that holds a `{placeholder}` is only known
    /// when a field is added and is left out.
    pub(super) fn named_analysis(&self) -> impl Iterator<Item = (&str, &str)> {
        self.mapping.iter().filter_map(|(key, value)| match value {
            Json::Str(name)
                if matches!(
                    key.as_str(),
                    "analyzer" | "search_analyzer" | "search_quote_analyzer" | "normalizer"
                ) && !name.contains('{') =>
            {
                Some((key.as_str(), name.as_str()))
            }
            _ => None,
        })
    }

    /// Whether the template applies to a field `name` at `path` that a
    /// value of `ty` adds (`DynamicTemplate.match`).
    pub fn matches(&self, path: &str, name: &str, ty: DynType) -> bool {
        let any = |list: &[String], text: &str| list.iter().any(|p| simple_match(p, text));
        if let Some(t) = &self.match_type
            && t != "*"
            && t != ty.name()
        {
            return false;
        }
        if self.unmatch_type.as_deref().is_some_and(|t| t == ty.name()) {
            return false;
        }
        if !self.path_match.is_empty() && !any(&self.path_match, path) {
            return false;
        }
        if any(&self.path_unmatch, path) {
            return false;
        }
        if !self.matches.is_empty() && !any(&self.matches, name) {
            return false;
        }
        !any(&self.unmatch, name)
    }

    /// The type a built field takes, and the field, as the template's
    /// mapping describes it with `{name}` and `{dynamic_type}` replaced.
    ///
    /// # Errors
    ///
    /// A mapping that names no type, an object type, or a bad parameter.
    pub fn build(&self, name: &str, ty: DynType) -> Result<Leaf, MappingError> {
        let mut members = self.mapping.clone();
        for (_, v) in &mut members {
            substitute(v, name, ty);
        }
        let Some(Json::Str(type_name)) = members.iter().find(|(k, _)| k == "type").map(|(_, v)| v)
        else {
            return Err(MappingError::mapper_parsing(&format!(
                "No type specified for field [{name}]"
            )));
        };
        if type_name == "object" || type_name == "nested" {
            return Err(MappingError::unsupported(&format!(
                "dynamic template [{}] mapping an object",
                self.name
            )));
        }
        let field_type: FieldType = resolve_type(type_name, name, "No handler for type")?;
        let leaf = Leaf::parse_typed(name, type_name, field_type, &members, false)?;
        if super::knn::is_native_ann(&leaf) {
            return Err(super::knn::native_ann_template_error());
        }
        super::knn_encoder::check_leaf(name, &leaf)?;
        Ok(leaf)
    }

    /// The template as `toXContent` writes it.
    pub fn write(&self, out: &mut String) {
        out.push('{');
        super::json::write_str(out, &self.name);
        out.push_str(":{");
        let mut first = true;
        for key in [
            "path_match",
            "path_unmatch",
            "match",
            "unmatch",
            "match_mapping_type",
            "unmatch_mapping_type",
        ] {
            if let Some((_, v)) = self.source.iter().find(|(k, _)| k == key) {
                if !first {
                    out.push(',');
                }
                first = false;
                super::json::write_str(out, key);
                out.push(':');
                out.push_str(&v.to_json());
            }
        }
        if !first {
            out.push(',');
        }
        out.push_str("\"mapping\":");
        out.push_str(&Json::Obj(self.mapping.clone()).to_json());
        out.push_str("}}");
    }
}

fn selects_native_ann(members: &[(String, Json)]) -> bool {
    members.iter().any(|(key, value)| match key.as_str() {
        "method" => {
            matches!(value.get("name"), Some(Json::Str(name))
                if name.eq_ignore_ascii_case("ivf") || name.eq_ignore_ascii_case("disk_hnsw") || name.contains("{name}"))
                && matches!(value.get("engine"), Some(Json::Str(engine))
                    if engine.eq_ignore_ascii_case("extended") || engine.contains("{name}"))
        }
        "properties" | "fields" => matches!(value, Json::Obj(fields) if fields.iter().any(
            |(_, field)| matches!(field, Json::Obj(members) if selects_native_ann(members))
        )),
        _ => false,
    })
}

/// `{name}` and `{dynamic_type}` in a mapping's strings.
fn substitute(value: &mut Json, name: &str, ty: DynType) {
    match value {
        Json::Str(s) => {
            *s = s
                .replace("{name}", name)
                .replace("{dynamic_type}", ty.default_mapping())
                .replace("{dynamicType}", ty.default_mapping());
        }
        Json::Arr(items) => items.iter_mut().for_each(|i| substitute(i, name, ty)),
        Json::Obj(members) => members
            .iter_mut()
            .for_each(|(_, v)| substitute(v, name, ty)),
        _ => {}
    }
}

/// `Regex.simpleMatch`: `*` matches any run of characters.
pub fn simple_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while ti < t.len() {
        if p.get(pi) == Some(&'*') {
            star = Some(pi);
            pi = pi.saturating_add(1);
            mark = ti;
        } else if p.get(pi) == t.get(ti) {
            pi = pi.saturating_add(1);
            ti = ti.saturating_add(1);
        } else if let Some(s) = star {
            pi = s.saturating_add(1);
            mark = mark.saturating_add(1);
            ti = mark;
        } else {
            return false;
        }
    }
    while p.get(pi) == Some(&'*') {
        pi = pi.saturating_add(1);
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapping::json;

    fn template(text: &str) -> Template {
        let entry = json::parse(text.as_bytes()).expect("json");
        Template::parse(&entry).expect("template")
    }

    #[test]
    fn a_pattern_matches_with_stars_anywhere() {
        assert!(simple_match("*_loc", "home_loc"));
        assert!(!simple_match("*_loc", "home_loc2"));
        assert!(simple_match("a*c*e", "abcde"));
        assert!(simple_match("*", ""));
        assert!(!simple_match("a", "b"));
    }

    #[test]
    fn a_template_matches_name_path_and_value_kind() {
        let t = template(
            r#"{"loc":{"match":"*_loc","unmatch":"bad_*","match_mapping_type":"string","mapping":{"type":"geo_point"}}}"#,
        );
        assert!(t.matches("a.home_loc", "home_loc", DynType::String));
        assert!(!t.matches("a.home_loc", "home_loc", DynType::Long));
        assert!(!t.matches("bad_loc", "bad_loc", DynType::String));
        let p = template(r#"{"p":{"path_match":"a.*","mapping":{"type":"keyword"}}}"#);
        assert!(p.matches("a.x", "x", DynType::Object));
        assert!(!p.matches("b.x", "x", DynType::Object));
    }

    #[test]
    fn a_template_builds_its_field_with_the_names_filled_in() {
        let t = template(r#"{"t":{"mapping":{"type":"{dynamic_type}","index":false}}}"#);
        let leaf = t.build("n", DynType::Long).expect("builds");
        assert_eq!(leaf.ty().name(), "long");
        let g = template(r#"{"g":{"match":"*","mapping":{"type":"geo_point"}}}"#);
        assert_eq!(
            g.build("x", DynType::String).expect("b").ty().name(),
            "geo_point"
        );
        let o = template(r#"{"o":{"mapping":{"type":"object"}}}"#);
        assert!(o.build("x", DynType::Object).is_err());
    }

    #[test]
    fn a_template_is_written_as_the_conditions_then_its_mapping() {
        let t = template(r#"{"loc":{"mapping":{"type":"geo_point"},"match":"*_loc"}}"#);
        let mut out = String::new();
        t.write(&mut out);
        assert_eq!(
            out,
            r#"{"loc":{"match":"*_loc","mapping":{"type":"geo_point"}}}"#
        );
    }

    #[test]
    fn each_condition_takes_a_string_or_a_list_and_each_narrows_the_match() {
        let list = template(
            r#"{"l":{"match":["a*","b*"],"unmatch":["*z"],"mapping":{"type":"keyword"}}}"#,
        );
        assert!(list.matches("a1", "a1", DynType::String));
        assert!(list.matches("b1", "b1", DynType::String));
        assert!(!list.matches("c1", "c1", DynType::String));
        assert!(!list.matches("az", "az", DynType::String));
        let path = template(
            r#"{"p":{"path_match":["o.*"],"path_unmatch":"o.skip*","mapping":{"type":"keyword"}}}"#,
        );
        assert!(path.matches("o.a", "a", DynType::String));
        assert!(!path.matches("o.skipped", "skipped", DynType::String));
        let ty = template(
            r#"{"t":{"match_mapping_type":"*","unmatch_mapping_type":"long","match_pattern":"simple","mapping":{"type":"keyword"}}}"#,
        );
        assert!(ty.matches("x", "x", DynType::String));
        assert!(!ty.matches("x", "x", DynType::Long));
        let mut out = String::new();
        ty.write(&mut out);
        assert!(
            out.contains(r#""match_mapping_type":"*","unmatch_mapping_type":"long""#),
            "{out}"
        );
        let bad = json::parse(br#"{"x":{"match":1,"mapping":{"type":"keyword"}}}"#).expect("json");
        assert!(Template::parse(&bad).is_err());
    }

    #[test]
    fn what_this_writer_does_not_serve_is_refused_by_name() {
        let entry = json::parse(
            br#"{"r":{"match":"x","match_pattern":"regex","mapping":{"type":"keyword"}}}"#,
        )
        .expect("json");
        assert!(Template::parse(&entry).is_err());
        let entry =
            json::parse(br#"{"r":{"mystery":1,"mapping":{"type":"keyword"}}}"#).expect("json");
        assert!(Template::parse(&entry).is_err());
    }
}
