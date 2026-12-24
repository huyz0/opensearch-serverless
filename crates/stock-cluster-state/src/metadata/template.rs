//! Legacy index templates (`_template`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/IndexTemplateMetadata.java`
//! and `TemplatesMetadata.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Map;
use crate::metadata::alias::{AliasMetadata, CompressedXContent};
use crate::wire::settings::Settings;
use crate::wire::{read_optional_vint, write_optional_vint, write_strings};

const WHAT: &str = "an index template";

/// `IndexTemplateMetadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexTemplateMetadata {
    /// Its name.
    pub name: String,
    /// Its order among matching templates.
    pub order: i32,
    /// The index patterns it matches.
    pub patterns: Vec<String>,
    /// The settings it applies.
    pub settings: Settings,
    /// Its mappings by type, compressed.
    pub mappings: Map<String, CompressedXContent>,
    /// Its aliases by name.
    pub aliases: Map<String, AliasMetadata>,
    /// Its user-given version.
    pub version: Option<i32>,
}

impl IndexTemplateMetadata {
    /// `IndexTemplateMetadata.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let name = input.string(WHAT)?;
        let order = input.int(WHAT)?;
        let patterns = input.string_array(WHAT)?;
        let settings = Settings::read(input)?;
        let count = input.count(2, WHAT)?;
        let mut mappings = Map::new();
        for _ in 0..count {
            let key = input.string(WHAT)?;
            mappings.insert(key, CompressedXContent::read(input)?);
        }
        let count = input.count(2, WHAT)?;
        let mut aliases = Map::new();
        for _ in 0..count {
            let alias = AliasMetadata::read(input)?;
            aliases.insert(alias.alias.clone(), alias);
        }
        Ok(Self {
            name,
            order,
            patterns,
            settings,
            mappings,
            aliases,
            version: read_optional_vint(input, WHAT)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.int(self.order)?;
        write_strings(out, &self.patterns)?;
        self.settings.write(out)?;
        out.count(self.mappings.len())?;
        for (key, mapping) in self.mappings.iter() {
            out.string(key)?;
            mapping.write(out)?;
        }
        out.count(self.aliases.len())?;
        for (_, alias) in self.aliases.iter() {
            alias.write(out)?;
        }
        write_optional_vint(out, self.version)
    }
}
