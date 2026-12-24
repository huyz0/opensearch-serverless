//! `component_template` and `index_template`: composable templates and the
//! component templates they are built from.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/ComponentTemplateMetadata.java`,
//! `ComponentTemplate.java`, `ComposableIndexTemplateMetadata.java`,
//! `ComposableIndexTemplate.java` and `Template.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::{insert_unique, read_string_map, write_string_map};
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;
use crate::metadata::alias::{AliasMetadata, CompressedXContent};
use crate::metadata::parts::Context;
use crate::wire::generic::{GenericValue, read_map};
use crate::wire::settings::Settings;
use crate::wire::{read_optional_string_list, write_optional_string_list};

/// `readOptionalVLong`: a flag, then a vlong.
fn read_optional_vlong(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<i64>, StateError> {
    if input.bool(what)? {
        Ok(Some(input.vlong(what)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalVLong`.
fn write_optional_vlong(out: &mut Output<'_>, value: Option<i64>) -> Result<(), StateError> {
    match value {
        None => Ok(out.bool(false)?),
        Some(value) => {
            out.bool(true)?;
            Ok(out.vlong(value)?)
        }
    }
}

/// `Template`: settings, mappings and aliases, each optional.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Template {
    /// The settings it applies.
    pub settings: Option<Settings>,
    /// Its mappings, compressed.
    pub mappings: Option<CompressedXContent>,
    /// Its aliases by name.
    pub aliases: Option<Map<String, AliasMetadata>>,
}

impl Template {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let settings = if input.bool("a template's settings")? {
            Some(Settings::read(input)?)
        } else {
            None
        };
        let mappings = if input.bool("a template's mappings")? {
            Some(CompressedXContent::read(input)?)
        } else {
            None
        };
        let aliases = if input.bool("a template's aliases")? {
            // A key, then an alias: at least two strings and four flags.
            let count = input.count(6, "a template's aliases")?;
            let mut aliases = Map::new();
            for _ in 0..count {
                let key = input.string("a template's alias name")?;
                let alias = AliasMetadata::read(input)?;
                insert_unique(&mut aliases, key, alias, "a template's aliases")?;
            }
            Some(aliases)
        } else {
            None
        };
        Ok(Self {
            settings,
            mappings,
            aliases,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.bool(self.settings.is_some())?;
        if let Some(settings) = &self.settings {
            settings.write(out)?;
        }
        out.bool(self.mappings.is_some())?;
        if let Some(mappings) = &self.mappings {
            mappings.write(out)?;
        }
        out.bool(self.aliases.is_some())?;
        if let Some(aliases) = &self.aliases {
            out.count(aliases.len())?;
            for (key, alias) in aliases.iter() {
                out.string(key)?;
                alias.write(out)?;
            }
        }
        Ok(())
    }
}

/// `ComponentTemplate`.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentTemplate {
    /// What it applies.
    pub template: Template,
    /// Its user-given version.
    pub version: Option<i64>,
    /// Its `_meta`, when set.
    pub metadata: Option<GenericValue>,
}

/// Three absent template parts, an absent version and an absent `_meta`.
const COMPONENT_MIN: usize = 5;

impl ComponentTemplate {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            template: Template::read(input)?,
            version: read_optional_vlong(input, "a component template's version")?,
            metadata: if input.bool("a component template's _meta")? {
                // Java writes an absent `_meta` as a false flag, never a
                // flagged null.
                match read_map(input)? {
                    GenericValue::Null => {
                        return Err(StateError::malformed(
                            "a component template's _meta",
                            "a flagged _meta is null",
                        ));
                    }
                    map => Some(map),
                }
            } else {
                None
            },
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        self.template.write(out)?;
        write_optional_vlong(out, self.version)?;
        out.bool(self.metadata.is_some())?;
        if let Some(metadata) = &self.metadata {
            metadata.write(out)?;
        }
        Ok(())
    }
}

/// `ComponentTemplateMetadata`: the component templates, by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComponentTemplates {
    /// The templates.
    pub templates: Map<String, ComponentTemplate>,
}

impl Value for ComponentTemplates {
    const NAME: &'static str = "component_template";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            templates: read_string_map(
                input,
                COMPONENT_MIN,
                "component templates",
                ComponentTemplate::read,
            )?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.templates, |o, t| t.write(o))
    }
}

impl MapValue for ComponentTemplates {
    type Entry = ComponentTemplate;

    fn entries(&self) -> &Map<String, ComponentTemplate> {
        &self.templates
    }

    fn from_entries(templates: Map<String, ComponentTemplate>) -> Self {
        Self { templates }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<ComponentTemplate, StateError> {
        ComponentTemplate::read(input)
    }

    fn write_entry(entry: &ComponentTemplate, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}

/// `ComposableIndexTemplate`.
#[derive(Debug, Clone, PartialEq)]
pub struct ComposableTemplate {
    /// The index patterns it matches.
    pub index_patterns: Vec<String>,
    /// What it applies itself, when set.
    pub template: Option<Template>,
    /// The component templates it is composed of, when set.
    pub composed_of: Option<Vec<String>>,
    /// Its priority among matching templates.
    pub priority: Option<i64>,
    /// Its user-given version.
    pub version: Option<i64>,
    /// Its `_meta`: a generic map, or null.
    pub metadata: GenericValue,
    /// Its data stream template: absent, or present with an optional
    /// timestamp field name.
    pub data_stream: Option<Option<String>>,
    /// The context it applies.
    pub context: Option<Context>,
}

/// An empty pattern list, five absent parts, a null `_meta` and two more.
const COMPOSABLE_MIN: usize = 8;

impl ComposableTemplate {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            index_patterns: input.string_array("a composable template's patterns")?,
            template: if input.bool("a composable template's template")? {
                Some(Template::read(input)?)
            } else {
                None
            },
            composed_of: read_optional_string_list(input, "a composable template's components")?,
            priority: read_optional_vlong(input, "a composable template's priority")?,
            version: read_optional_vlong(input, "a composable template's version")?,
            metadata: read_map(input)?,
            data_stream: if input.bool("a composable template's data stream")? {
                if input.bool("a data stream template's timestamp field")? {
                    Some(Some(
                        input.string("a data stream template's timestamp field")?,
                    ))
                } else {
                    Some(None)
                }
            } else {
                None
            },
            context: if input.bool("a composable template's context")? {
                Some(Context::read(input)?)
            } else {
                None
            },
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.count(self.index_patterns.len())?;
        for pattern in &self.index_patterns {
            out.string(pattern)?;
        }
        out.bool(self.template.is_some())?;
        if let Some(template) = &self.template {
            template.write(out)?;
        }
        write_optional_string_list(out, self.composed_of.as_deref())?;
        write_optional_vlong(out, self.priority)?;
        write_optional_vlong(out, self.version)?;
        self.metadata.write(out)?;
        out.bool(self.data_stream.is_some())?;
        if let Some(field) = &self.data_stream {
            out.optional_string(field.as_deref())?;
        }
        out.bool(self.context.is_some())?;
        if let Some(context) = &self.context {
            context.write(out)?;
        }
        Ok(())
    }
}

/// `ComposableIndexTemplateMetadata`: the composable templates, by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComposableTemplates {
    /// The templates.
    pub templates: Map<String, ComposableTemplate>,
}

impl Value for ComposableTemplates {
    const NAME: &'static str = "index_template";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            templates: read_string_map(
                input,
                COMPOSABLE_MIN,
                "composable templates",
                ComposableTemplate::read,
            )?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.templates, |o, t| t.write(o))
    }
}

impl MapValue for ComposableTemplates {
    type Entry = ComposableTemplate;

    fn entries(&self) -> &Map<String, ComposableTemplate> {
        &self.templates
    }

    fn from_entries(templates: Map<String, ComposableTemplate>) -> Self {
        Self { templates }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<ComposableTemplate, StateError> {
        ComposableTemplate::read(input)
    }

    fn write_entry(entry: &ComposableTemplate, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What 3.10.0 writes that a one-node REST scenario cannot: a context
    /// and a data stream template naming its timestamp field.
    #[test]
    fn a_context_and_a_timestamp_field_round_trip() {
        let template = ComposableTemplate {
            index_patterns: vec!["m-*".to_owned()],
            template: Some(Template::default()),
            composed_of: None,
            priority: Some(1),
            version: None,
            metadata: GenericValue::Null,
            data_stream: Some(Some("ts".to_owned())),
            context: Some(Context {
                name: "metrics".to_owned(),
                version: Some("1".to_owned()),
                params: GenericValue::Null,
            }),
        };
        let mut buf = Vec::new();
        template.write(&mut Output::new(&mut buf, 1 << 10)).unwrap();
        let mut input = Input::new(&buf);
        assert_eq!(ComposableTemplate::read(&mut input).unwrap(), template);
        assert_eq!(input.remaining(), 0);
        // Every prefix is refused, never read short.
        for len in 0..buf.len() {
            assert!(ComposableTemplate::read(&mut Input::new(&buf[..len])).is_err());
        }
    }

    #[test]
    fn a_flagged_null_meta_is_refused() {
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        Template::default().write(&mut out).unwrap();
        out.bool(false).unwrap();
        out.bool(true).unwrap();
        GenericValue::Null.write(&mut out).unwrap();
        assert!(ComponentTemplate::read(&mut Input::new(&buf)).is_err());
    }

    #[test]
    fn an_alias_named_twice_is_refused() {
        let alias = |o: &mut Output<'_>| {
            o.string("a").unwrap();
            AliasMetadata {
                alias: "a".to_owned(),
                filter: None,
                index_routing: None,
                search_routing: None,
                write_index: None,
                is_hidden: None,
            }
            .write(o)
            .unwrap();
        };
        let mut buf = Vec::new();
        let mut out = Output::new(&mut buf, 1 << 10);
        out.bool(false).unwrap();
        out.bool(false).unwrap();
        out.bool(true).unwrap();
        out.count(2).unwrap();
        alias(&mut out);
        alias(&mut out);
        assert!(Template::read(&mut Input::new(&buf)).is_err());
    }
}
