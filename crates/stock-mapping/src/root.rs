//! `RootObjectMapper`: the root object's own options (dynamic date
//! formats, dynamic templates, date and numeric detection), their parse,
//! their `MAPPING_UPDATE` merge and their place in `toXContent`.
//!
//! Dynamic templates are only carried: the leader never evaluates them,
//! and a dynamic mapping update never holds any.

use oss_doc::mapping::json::{Json, java_cmp};

use crate::ctx::IndexContext;
use crate::error::{Failure, Result};
use crate::node::{self, Members};
use crate::object::Object;
use crate::types::date::known_format;
use crate::write::Out;

/// `XContentFieldType` names, in Java's order.
const MATCH_TYPES: &[&str] = &[
    "object", "string", "long", "double", "boolean", "date", "binary",
];

/// One `DynamicTemplate`, as it is written back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Template {
    name: String,
    match_: Option<String>,
    path_match: Option<String>,
    unmatch: Option<String>,
    path_unmatch: Option<String>,
    /// A named `XContentFieldType`; `None` for `*` or none given.
    match_type: Option<String>,
    regex: bool,
    mapping: Members,
}

impl Template {
    /// `DynamicTemplate.parse`. `trusted` is a mapping Java already holds,
    /// whose regex patterns Java has checked.
    fn parse(name: &str, conf: &Members, trusted: bool) -> Result<Self> {
        let mut t = Self {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            name: name.to_owned(),
            match_: None,
            path_match: None,
            unmatch: None,
            path_unmatch: None,
            match_type: None,
            regex: false,
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            mapping: Vec::new(),
        };
        let mut match_type = None;
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut pattern = "simple".to_owned();
        let mut mapping = None;
        for (key, value) in conf {
            match key.as_str() {
                "match" => t.match_ = Some(node::string(value, key)?),
                "path_match" => t.path_match = Some(node::string(value, key)?),
                "unmatch" => t.unmatch = Some(node::string(value, key)?),
                "path_unmatch" => t.path_unmatch = Some(node::string(value, key)?),
                "match_mapping_type" => match_type = Some(node::string(value, key)?),
                "match_pattern" => pattern = node::string(value, key)?,
                "mapping" => match value {
                    Json::Obj(m) => mapping = Some(m.clone()),
                    _ => {
                        return Err(Failure::unsupported(
                            "a dynamic template [mapping] that is not an object",
                        ));
                    }
                },
                _ => {
                    // ALLOC: error path; one message.
                    return Err(Failure::illegal(format!(
                        "Illegal dynamic template parameter: [{key}]"
                    )));
                }
            }
        }
        if t.match_.is_none() && t.path_match.is_none() && match_type.is_none() {
            // ALLOC: error path; one message.
            return Err(Failure::parsing(format!(
                "template must have match, path_match or match_mapping_type set {}",
                Json::Obj(conf.clone()).java_string()
            )));
        }
        let Some(mapping) = mapping else {
            return Err(Failure::parsing("template must have mapping set"));
        };
        t.mapping = mapping;
        if let Some(mt) = match_type.filter(|mt| mt != "*") {
            if !MATCH_TYPES.contains(&mt.as_str()) {
                return Err(Failure::unsupported(format_args!(
                    "a dynamic template matching type [{mt}]"
                )));
            }
            t.match_type = Some(mt);
        }
        t.regex = match pattern.as_str() {
            "simple" => false,
            "regex" if trusted => true,
            "regex" => return Err(Failure::unsupported("a regex dynamic template")),
            other => {
                // ALLOC: error path; one message.
                return Err(Failure::illegal(format!(
                    "No matching pattern matched on [{other}]"
                )));
            }
        };
        Ok(t)
    }

    /// `DynamicTemplate.toXContent`, under its name.
    fn write(&self, out: &mut Out) {
        out.begin_object();
        out.key(&self.name);
        out.begin_object();
        for (key, value) in [
            ("match", &self.match_),
            ("path_match", &self.path_match),
            ("unmatch", &self.unmatch),
            ("path_unmatch", &self.path_unmatch),
        ] {
            if let Some(v) = value {
                out.key(key);
                out.string(v);
            }
        }
        match &self.match_type {
            Some(mt) => {
                out.key("match_mapping_type");
                out.string(mt);
            }
            None if self.match_.is_none() && self.path_match.is_none() => {
                out.key("match_mapping_type");
                out.string("*");
            }
            None => {}
        }
        if self.regex {
            out.key("match_pattern");
            out.string("regex");
        }
        // `new TreeMap<>(mapping)`: the top level sorted.
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
        let mut sorted: Vec<&(String, Json)> = self.mapping.iter().collect();
        sorted.sort_by(|a, b| java_cmp(&a.0, &b.0));
        out.key("mapping");
        out.begin_object();
        for (key, value) in sorted {
            out.key(key);
            out.json(value);
        }
        out.end_object();
        out.end_object();
        out.end_object();
    }
}

/// The root object: its object part (named by the mapping type) and its
/// own options, each `Some` when given.
#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub object: Object,
    date_formats: Option<Vec<String>>,
    templates: Option<Vec<Template>>,
    date_detection: Option<bool>,
    numeric_detection: Option<bool>,
}

impl Root {
    /// `RootObjectMapper.TypeParser.parse` then `build`: takes the keys it
    /// knows from `mapping` and leaves the rest. `trusted` is a mapping Java
    /// already holds.
    pub(crate) fn parse(
        ctx: &IndexContext,
        type_name: &str,
        mapping: &mut Members,
        trusted: bool,
    ) -> Result<Self> {
        if node::get(mapping, "disable_objects").is_some() {
            return Err(Failure::unsupported("[disable_objects]"));
        }
        for refused in ["composite", "context_aware_grouping", "dynamic_properties"] {
            if node::get(mapping, refused).is_some() {
                return Err(Failure::unsupported(format_args!("[{refused}]")));
            }
        }
        let mut root = Self {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            object: Object::plain(type_name, String::new()),
            date_formats: None,
            templates: None,
            date_detection: None,
            numeric_detection: None,
        };
        node::take_each(mapping, |key, value| {
            Ok(root.object.parse_option(ctx, key, value)?
                || root.process_field(ctx, key, value, trusted)?)
        })?;
        root.object.build(ctx)?;
        Ok(root)
    }

    /// `processField`: whether `key` is a root option, read.
    fn process_field(
        &mut self,
        ctx: &IndexContext,
        key: &str,
        value: &Json,
        trusted: bool,
    ) -> Result<bool> {
        match key {
            "date_formats" | "dynamic_date_formats" => {
                self.date_formats = Some(date_formats(ctx, value)?)
            }
            "dynamic_templates" => self.templates = Some(templates(value, trusted)?),
            "date_detection" => {
                self.date_detection = Some(node::boolean_named(value, "date_detection")?)
            }
            "numeric_detection" => {
                self.numeric_detection = Some(node::boolean_named(value, "numeric_detection")?)
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `RootObjectMapper.merge` with `MAPPING_UPDATE`: the object merge,
    /// then each option given in `incoming` replaces this one's.
    pub(crate) fn merge(&self, ctx: &IndexContext, incoming: &Root) -> Result<Root> {
        let mut object = self.object.clone();
        object.merge_options(&incoming.object)?;
        object.merge_children(ctx, &incoming.object.mappers)?;
        Ok(Root {
            object,
            date_formats: incoming
                .date_formats
                .clone()
                .or_else(|| self.date_formats.clone()),
            templates: incoming
                .templates
                .clone()
                .or_else(|| self.templates.clone()),
            date_detection: incoming.date_detection.or(self.date_detection),
            numeric_detection: incoming.numeric_detection.or(self.numeric_detection),
        })
    }

    /// `Mapping.toXContent`: the root object with `custom` (the `_meta`
    /// and metadata fields) then the root options before `properties`.
    pub(crate) fn write(&self, ctx: &IndexContext, out: &mut Out, custom: impl FnOnce(&mut Out)) {
        self.object.write_with(ctx, out, true, |out| {
            custom(out);
            self.write_options(out);
        });
    }

    /// `RootObjectMapper.doXContent`.
    fn write_options(&self, out: &mut Out) {
        if let Some(formats) = &self.date_formats {
            out.key("dynamic_date_formats");
            out.begin_array();
            for f in formats {
                out.string(f);
            }
            out.end_array();
        }
        if let Some(templates) = &self.templates {
            out.key("dynamic_templates");
            out.begin_array();
            for t in templates {
                t.write(out);
            }
            out.end_array();
        }
        for (key, value) in [
            ("date_detection", self.date_detection),
            ("numeric_detection", self.numeric_detection),
        ] {
            if let Some(v) = value {
                out.key(key);
                out.bool(v);
            }
        }
    }
}

/// `dynamic_date_formats`: a list, `none`, or one format.
fn date_formats(ctx: &IndexContext, value: &Json) -> Result<Vec<String>> {
    match value {
        Json::Arr(items) => {
            // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
            let mut formats = Vec::with_capacity(items.len());
            for item in items {
                let text = node::string(item, "dynamic_date_formats")?;
                if text.starts_with("epoch_") {
                    // ALLOC: error path; one message.
                    return Err(Failure::parsing(format!(
                        "Epoch [{text}] is not supported as dynamic date format"
                    )));
                }
                formats.push(date_format(ctx, item)?);
            }
            Ok(formats)
        }
        Json::Null => Err(Failure::unsupported("a null [dynamic_date_formats]")),
        // ALLOC: error path; one message.
        other if node::text(other) == "none" => Ok(Vec::new()),
        other => Ok(vec![date_format(ctx, other)?]),
    }
}

/// `parseDateTimeFormatter`: a string the port knows, or one Java already
/// took for the index, written back as given.
fn date_format(ctx: &IndexContext, value: &Json) -> Result<String> {
    let Json::Str(pattern) = value else {
        // ALLOC: error path; one message.
        return Err(Failure::illegal(format!(
            "Invalid format: [{}]: expected string value",
            node::text(value)
        )));
    };
    if !ctx.trusts(pattern) && (pattern.starts_with('8') || !known_format(pattern)) {
        return Err(Failure::unsupported(format_args!(
            "the dynamic date format [{pattern}]"
        )));
    }
    Ok(pattern.clone())
}

/// `dynamic_templates`: a list of one-member objects.
fn templates(value: &Json, trusted: bool) -> Result<Vec<Template>> {
    let Json::Arr(items) = value else {
        return Err(Failure::parsing(
            "Dynamic template syntax error. An array of named objects is expected.",
        ));
    };
    // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Json::Obj(entry) = item else {
            return Err(Failure::unsupported(
                "a dynamic template that is not an object",
            ));
        };
        let [(name, conf)] = entry.as_slice() else {
            return Err(Failure::parsing(
                "A dynamic template must be defined with a name",
            ));
        };
        let Json::Obj(conf) = conf else {
            return Err(Failure::unsupported(
                "a dynamic template that is not an object",
            ));
        };
        out.push(Template::parse(name, conf, trusted)?);
    }
    Ok(out)
}

#[cfg(test)]
#[path = "root_tests.rs"]
mod tests;
