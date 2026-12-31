//! `ObjectMapper` for `object` and `nested`: its type parser (with
//! `parseProperties`, dotted names becoming objects), its merge and its
//! `toXContent`.

use oss_doc::mapping::json::{Json, java_cmp};

use crate::ctx::IndexContext;
use crate::error::{Failure, Kind, Result};
use crate::field::{Field, join};
use crate::node::{self, Members};
use crate::types;
use crate::write::Out;

/// `ObjectMapper.Dynamic`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dynamic {
    True,
    False,
    Strict,
    StrictAllowTemplates,
    FalseAllowTemplates,
}

impl Dynamic {
    fn name(self) -> &'static str {
        match self {
            Self::True => "true",
            Self::False => "false",
            Self::Strict => "strict",
            Self::StrictAllowTemplates => "strict_allow_templates",
            Self::FalseAllowTemplates => "false_allow_templates",
        }
    }
}

/// `ObjectMapper.Nested` of a nested object: its includes, each with
/// whether it was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Nested {
    pub include_in_parent: (bool, bool),
    pub include_in_root: (bool, bool),
}

/// A child of an object.
#[derive(Clone, Debug)]
pub(crate) enum Mapper {
    Object(Object),
    Field(Field),
}

impl Mapper {
    pub(crate) fn simple(&self) -> &str {
        match self {
            Self::Object(o) => &o.simple,
            Self::Field(f) => &f.simple,
        }
    }

    pub(crate) fn full(&self) -> &str {
        match self {
            Self::Object(o) => &o.full,
            Self::Field(f) => &f.full,
        }
    }

    /// `Mapper.merge`, as `ObjectMapper.Builder.build` and `doMerge` call it.
    fn merge(&self, ctx: &IndexContext, incoming: &Mapper) -> Result<Mapper> {
        match (self, incoming) {
            (Self::Object(o), _) => o.merge(ctx, incoming).map(Mapper::Object),
            (Self::Field(_), Self::Object(other)) => Err(Failure::illegal(format!(
                "can't merge a non object mapping [{}] with an object mapping",
                other.full
            ))),
            (Self::Field(f), Self::Field(other)) => f.merge(ctx, other).map(Mapper::Field),
        }
    }

    fn write(&self, ctx: &IndexContext, out: &mut Out) {
        match self {
            Self::Object(o) => o.write(ctx, out, |_| {}),
            Self::Field(f) => f.write(ctx, out),
        }
    }
}

/// An object, or the root's object part.
#[derive(Clone, Debug)]
pub(crate) struct Object {
    pub simple: String,
    pub full: String,
    pub nested: Option<Nested>,
    pub dynamic: Option<Dynamic>,
    /// `enabled`, and whether it was given.
    pub enabled: (bool, bool),
    pub mappers: Vec<Mapper>,
}

impl Object {
    /// An object with nothing set, as an intermediate of a dotted name.
    pub(crate) fn plain(simple: &str, full: String) -> Self {
        Self {
            simple: simple.to_owned(),
            full,
            nested: None,
            dynamic: None,
            enabled: (true, false),
            mappers: Vec::new(),
        }
    }

    /// `ObjectMapper.TypeParser.parse` then `build`: the object `simple`
    /// under `path`, from its members (with `type`). What it does not take
    /// is left in `members`.
    pub(crate) fn parse(
        ctx: &IndexContext,
        simple: &str,
        path: &str,
        members: &mut Members,
    ) -> Result<Self> {
        let mut object = Self::plain(simple, join(path, simple));
        object.parse_nested(members)?;
        if node::take(members, "disable_objects").is_some() {
            return Err(Failure::unsupported("[disable_objects]"));
        }
        if node::get(members, "composite").is_some() {
            return Err(Failure::unsupported("[composite]"));
        }
        node::take_each(members, |key, value| object.parse_option(ctx, key, value))?;
        Ok(object)
    }

    /// `parseNested`: the type and the nested includes.
    fn parse_nested(&mut self, members: &mut Members) -> Result<()> {
        let nested = match node::get(members, "type").map(node::text).as_deref() {
            None | Some("object") => false,
            Some("nested") => true,
            Some(other) => {
                return Err(Failure::parsing(format!(
                    "Trying to parse an object but has a different type [{other}] for [{}]",
                    self.simple
                )));
            }
        };
        let mut includes = [(false, false); 2];
        for (slot, key) in includes
            .iter_mut()
            .zip(["include_in_parent", "include_in_root"])
        {
            if let Some(v) = node::take(members, key) {
                *slot = (
                    node::boolean_named(&v, &format!("{}.{key}", self.simple))?,
                    true,
                );
            }
        }
        if nested {
            self.nested = Some(Nested {
                include_in_parent: includes[0],
                include_in_root: includes[1],
            });
        }
        Ok(())
    }

    /// `parseObjectOrDocumentTypeProperties`: whether `key` was taken.
    pub(crate) fn parse_option(
        &mut self,
        ctx: &IndexContext,
        key: &str,
        value: &Json,
    ) -> Result<bool> {
        match key {
            "dynamic" => {
                let text = node::text(value);
                self.dynamic = Some(match text.to_ascii_lowercase().as_str() {
                    "strict" => Dynamic::Strict,
                    "strict_allow_templates" => Dynamic::StrictAllowTemplates,
                    "false_allow_templates" => Dynamic::FalseAllowTemplates,
                    _ if node::boolean_named(value, "dynamic.dynamic")? => Dynamic::True,
                    _ => Dynamic::False,
                });
            }
            "enabled" => self.enabled = (node::boolean_named(value, "enabled.enabled")?, true),
            "derived" => match value {
                Json::Arr(items) if items.is_empty() => {}
                Json::Obj(_) => return Err(Failure::unsupported("[derived] fields")),
                _ => {
                    return Err(Failure::new(
                        Kind::OpenSearchParse,
                        "derived must be a map type",
                    ));
                }
            },
            "properties" => match value {
                Json::Arr(items) if items.is_empty() => {}
                Json::Obj(props) => self.parse_properties(ctx, props)?,
                _ => {
                    return Err(Failure::new(
                        Kind::OpenSearchParse,
                        "properties must be a map type",
                    ));
                }
            },
            "include_in_all" => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `parseProperties`, then `Builder.build`'s merge of children of one name.
    fn parse_properties(&mut self, ctx: &IndexContext, props: &Members) -> Result<()> {
        for (name, value) in props {
            let mapper = match value {
                Json::Obj(prop) => parse_property(ctx, name, &self.full, prop.clone())?,
                Json::Arr(items) if items.is_empty() => continue,
                _ => {
                    return Err(Failure::parsing(format!(
                        "Expected map for property [fields] on field [{name}] but got a class java.lang.String"
                    )));
                }
            };
            self.merge_child(ctx, &mapper)?;
        }
        Ok(())
    }

    /// `ObjectMapper.merge` with `MAPPING_UPDATE`.
    pub(crate) fn merge(&self, ctx: &IndexContext, incoming: &Mapper) -> Result<Object> {
        let Mapper::Object(other) = incoming else {
            return Err(Failure::illegal(format!(
                "can't merge a non object mapping [{}] with an object mapping",
                incoming.full()
            )));
        };
        let mut merged = self.clone();
        merged.merge_options(other)?;
        for child in &other.mappers {
            merged.merge_child(ctx, child)?;
        }
        Ok(merged)
    }

    /// `doMerge` of one incoming child: added, or merged into this
    /// object's child of its name.
    pub(crate) fn merge_child(&mut self, ctx: &IndexContext, child: &Mapper) -> Result<()> {
        match self
            .mappers
            .iter()
            .position(|m| m.simple() == child.simple())
        {
            None => self.mappers.push(child.clone()),
            Some(at) => {
                let next = self.mappers[at].merge(ctx, child)?;
                self.mappers[at] = next;
            }
        }
        Ok(())
    }

    /// `name()`: the full path, or the mapping type for the root.
    fn name(&self) -> &str {
        if self.full.is_empty() {
            &self.simple
        } else {
            &self.full
        }
    }

    /// `doMerge`'s checks of the object's own options.
    pub(crate) fn merge_options(&mut self, other: &Object) -> Result<()> {
        match (&self.nested, &other.nested) {
            (Some(_), None) => {
                return Err(Failure::illegal(
                    "cannot change object mapping from nested to non-nested",
                ));
            }
            (None, Some(_)) => {
                return Err(Failure::illegal(
                    "cannot change object mapping from non-nested to nested",
                ));
            }
            (Some(mine), Some(theirs)) => {
                if mine.include_in_parent.0 != theirs.include_in_parent.0 {
                    return Err(Failure::mapper(
                        "the [include_in_parent] parameter can't be updated on a nested object mapping",
                    ));
                }
                if mine.include_in_root.0 != theirs.include_in_root.0 {
                    return Err(Failure::mapper(
                        "the [include_in_root] parameter can't be updated on a nested object mapping",
                    ));
                }
            }
            (None, None) => {}
        }
        if other.dynamic.is_some() {
            self.dynamic = other.dynamic;
        }
        if self.enabled.0 != other.enabled.0 {
            return Err(Failure::mapper(format!(
                "the [enabled] parameter can't be updated for the object mapping [{}]",
                self.name()
            )));
        }
        Ok(())
    }

    /// `ObjectMapper.toXContent`; `custom` writes the root's own members.
    pub(crate) fn write(&self, ctx: &IndexContext, out: &mut Out, custom: impl FnOnce(&mut Out)) {
        self.write_with(ctx, out, false, custom);
    }

    /// As [`Object::write`]; `root` says a custom part is present, so an
    /// empty object does not write its type.
    pub(crate) fn write_with(
        &self,
        ctx: &IndexContext,
        out: &mut Out,
        root: bool,
        custom: impl FnOnce(&mut Out),
    ) {
        out.key(&self.simple);
        out.begin_object();
        if let Some(nested) = &self.nested {
            out.key("type");
            out.string("nested");
            if nested.include_in_parent.0 {
                out.key("include_in_parent");
                out.bool(true);
            }
            if nested.include_in_root.0 {
                out.key("include_in_root");
                out.bool(true);
            }
        } else if self.mappers.is_empty() && !root {
            out.key("type");
            out.string("object");
        }
        if let Some(d) = self.dynamic {
            out.key("dynamic");
            out.string(d.name());
        }
        if !self.enabled.0 {
            out.key("enabled");
            out.bool(false);
        }
        custom(out);
        if !self.mappers.is_empty() {
            let mut sorted: Vec<&Mapper> = self.mappers.iter().collect();
            sorted.sort_by(|a, b| java_cmp(a.full(), b.full()));
            out.key("properties");
            out.begin_object();
            for m in sorted {
                m.write(ctx, out);
            }
            out.end_object();
        }
        out.end_object();
    }

    /// `RootObjectMapper.fixRedundantIncludes` below this object.
    pub(crate) fn fix_redundant_includes(&mut self, parent_included: bool) {
        for m in &mut self.mappers {
            if let Mapper::Object(child) = m {
                let mut via_parent = false;
                let mut in_root = false;
                if let Some(nested) = &mut child.nested {
                    via_parent = parent_included && nested.include_in_parent.0;
                    in_root = nested.include_in_root.0;
                    if via_parent && in_root {
                        nested.include_in_parent = (true, true);
                        nested.include_in_root = (false, true);
                    }
                }
                child.fix_redundant_includes(via_parent || in_root);
            }
        }
    }
}

/// One member of `properties`: its type named or derived, its parser, the
/// objects its dotted name implies, and nothing left unread.
fn parse_property(ctx: &IndexContext, name: &str, path: &str, mut prop: Members) -> Result<Mapper> {
    let type_name = match node::get(&prop, "type") {
        Some(t) => node::text(t),
        None if node::get(&prop, "properties").is_some_and(|p| *p != Json::Null) => "object".into(),
        None if prop.len() == 1 && node::get(&prop, "enabled").is_some() => "object".into(),
        None => {
            return Err(Failure::parsing(format!(
                "No type specified for field [{name}]"
            )));
        }
    };
    // `String.split("\\.")`: trailing empty parts dropped.
    let mut parts: Vec<&str> = name.split('.').collect();
    while parts.last() == Some(&"") {
        parts.pop();
    }
    let Some((leaf, parents)) = parts.split_last() else {
        return Err(Failure::parsing(format!("Invalid field name {name}")));
    };
    let mut leaf_path = path.to_owned();
    for p in parents {
        leaf_path = join(&leaf_path, p);
    }
    let mut mapper = if type_name == "object" || type_name == "nested" {
        let object = Object::parse(ctx, leaf, &leaf_path, &mut prop)?;
        node::take(&mut prop, "type");
        node::check_field_remaining(name, &prop)?;
        Mapper::Object(object)
    } else {
        let ty = types::leaf(&type_name)?;
        node::take(&mut prop, "type");
        Mapper::Field(Field::parse(ctx, ty, &type_name, leaf, &leaf_path, prop)?)
    };
    for (depth, p) in parents.iter().enumerate().rev() {
        let parent_path = parents[..depth]
            .iter()
            .fold(path.to_owned(), |acc, q| join(&acc, q));
        let mut intermediate = Object::plain(p, join(&parent_path, p));
        intermediate.mappers.push(mapper);
        mapper = Mapper::Object(intermediate);
    }
    Ok(mapper)
}

#[cfg(test)]
#[path = "object_tests.rs"]
mod tests;
