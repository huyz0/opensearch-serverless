//! One index's metadata (`IndexMetadata`), in full form.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/IndexMetadata.java`
//! (`readFrom`, `writeTo`) at 3.10.0: wire 3.6.0 and later, so primary
//! terms travel as a map after the split-shards record, not as an array.

use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::{Map, Set};
use crate::metadata::alias::AliasMetadata;
use crate::metadata::parts::{
    Context, MappingMetadata, RolloverInfo, SplitShardsMetadata, StringMap,
};
use crate::wire::settings::Settings;
use crate::wire::write_strings;

const WHAT: &str = "index metadata";

/// `IndexMetadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexMetadata {
    /// The index name (its uuid is the `index.uuid` setting).
    pub name: String,
    /// The metadata version.
    pub version: i64,
    /// The mapping version.
    pub mapping_version: i64,
    /// The settings version.
    pub settings_version: i64,
    /// The aliases version.
    pub aliases_version: i64,
    /// The routing shard count.
    pub routing_num_shards: i32,
    /// `State.id`: 0 open, 1 closed.
    pub state: u8,
    /// The index settings.
    pub settings: Settings,
    /// Mappings by type.
    pub mappings: Map<String, MappingMetadata>,
    /// Aliases by name.
    pub aliases: Map<String, AliasMetadata>,
    /// Custom data maps by key.
    pub custom_data: Map<String, StringMap>,
    /// In-sync allocation ids by shard number.
    pub in_sync_allocation_ids: Map<i32, Set<String>>,
    /// Rollover infos by alias.
    pub rollover_infos: Map<String, RolloverInfo>,
    /// Whether it is a system index.
    pub system: bool,
    /// Its context, when it has one.
    pub context: Option<Context>,
    /// Whether pull-based ingestion is paused, when it has an ingestion status.
    pub ingestion_paused: Option<bool>,
    /// The split-shards record.
    pub split_shards: SplitShardsMetadata,
    /// Primary terms by shard number.
    pub primary_terms: Map<i32, i64>,
}

/// Reads `State.fromId`.
pub(crate) fn read_state(input: &mut Input<'_>) -> Result<u8, StateError> {
    let state = input.byte(WHAT)?;
    if state > 1 {
        return Err(StateError::malformed(WHAT, "an index state is 0 or 1"));
    }
    Ok(state)
}

/// `readOptionalWriteable(Context::new)`.
pub(crate) fn read_context(input: &mut Input<'_>) -> Result<Option<Context>, StateError> {
    if input.bool(WHAT)? {
        Ok(Some(Context::read(input)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalWriteable(context)`.
pub(crate) fn write_context(
    out: &mut Output<'_>,
    context: Option<&Context>,
) -> Result<(), StateError> {
    match context {
        None => Ok(out.bool(false)?),
        Some(c) => {
            out.bool(true)?;
            c.write(out)
        }
    }
}

/// `readOptionalWriteable(IngestionStatus::new)`.
pub(crate) fn read_ingestion(input: &mut Input<'_>) -> Result<Option<bool>, StateError> {
    if input.bool(WHAT)? {
        Ok(Some(input.bool(WHAT)?))
    } else {
        Ok(None)
    }
}

/// `writeOptionalWriteable(ingestionStatus)`.
pub(crate) fn write_ingestion(
    out: &mut Output<'_>,
    paused: Option<bool>,
) -> Result<(), StateError> {
    match paused {
        None => Ok(out.bool(false)?),
        Some(p) => {
            out.bool(true)?;
            Ok(out.bool(p)?)
        }
    }
}

/// `readMap(readInt, readLong)`.
pub(crate) fn read_primary_terms(input: &mut Input<'_>) -> Result<Map<i32, i64>, StateError> {
    let count = input.count(12, WHAT)?;
    let mut terms = Map::new();
    for _ in 0..count {
        let shard = input.int(WHAT)?;
        terms.insert(shard, input.long(WHAT)?);
    }
    Ok(terms)
}

/// `writeMap(primaryTermsMap, writeInt, writeLong)`.
pub(crate) fn write_primary_terms(
    out: &mut Output<'_>,
    terms: &Map<i32, i64>,
) -> Result<(), StateError> {
    out.count(terms.len())?;
    for (shard, term) in terms.iter() {
        out.int(*shard)?;
        out.long(*term)?;
    }
    Ok(())
}

/// `StringSetValueSerializer.read`: a string array as a set.
pub(crate) fn read_id_set(input: &mut Input<'_>) -> Result<Set<String>, StateError> {
    Ok(Set::from_vec(input.string_array(WHAT)?))
}

/// `StringSetValueSerializer.write`.
pub(crate) fn write_id_set(out: &mut Output<'_>, ids: &Set<String>) -> Result<(), StateError> {
    write_strings(out, ids.as_slice())
}

impl IndexMetadata {
    /// `IndexMetadata.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let name = input.string(WHAT)?;
        let version = input.long(WHAT)?;
        let mapping_version = input.vlong(WHAT)?;
        let settings_version = input.vlong(WHAT)?;
        let aliases_version = input.vlong(WHAT)?;
        let routing_num_shards = input.int(WHAT)?;
        let state = read_state(input)?;
        let settings = Settings::read(input)?;
        let count = input.count(3, WHAT)?;
        let mut mappings = Map::new();
        for _ in 0..count {
            let mapping = MappingMetadata::read(input)?;
            mappings.insert(mapping.type_name.clone(), mapping);
        }
        let count = input.count(5, WHAT)?;
        let mut aliases = Map::new();
        for _ in 0..count {
            let alias = AliasMetadata::read(input)?;
            aliases.insert(alias.alias.clone(), alias);
        }
        let count = input.count(2, WHAT)?;
        let mut custom_data = Map::new();
        for _ in 0..count {
            let key = input.string(WHAT)?;
            custom_data.insert(key, StringMap::read(input)?);
        }
        let count = input.count(2, WHAT)?;
        let mut in_sync_allocation_ids = Map::new();
        for _ in 0..count {
            let shard = input.vint(WHAT)?;
            in_sync_allocation_ids.insert(shard, read_id_set(input)?);
        }
        let count = input.count(3, WHAT)?;
        let mut rollover_infos = Map::new();
        for _ in 0..count {
            let info = RolloverInfo::read(input)?;
            rollover_infos.insert(info.alias.clone(), info);
        }
        Ok(Self {
            name,
            version,
            mapping_version,
            settings_version,
            aliases_version,
            routing_num_shards,
            state,
            settings,
            mappings,
            aliases,
            custom_data,
            in_sync_allocation_ids,
            rollover_infos,
            system: input.bool(WHAT)?,
            context: read_context(input)?,
            ingestion_paused: read_ingestion(input)?,
            split_shards: SplitShardsMetadata::read(input)?,
            primary_terms: read_primary_terms(input)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.long(self.version)?;
        out.vlong(self.mapping_version)?;
        out.vlong(self.settings_version)?;
        out.vlong(self.aliases_version)?;
        out.int(self.routing_num_shards)?;
        out.byte(self.state)?;
        self.settings.write(out)?;
        out.count(self.mappings.len())?;
        for (_, mapping) in self.mappings.iter() {
            mapping.write(out)?;
        }
        out.count(self.aliases.len())?;
        for (_, alias) in self.aliases.iter() {
            alias.write(out)?;
        }
        out.count(self.custom_data.len())?;
        for (key, data) in self.custom_data.iter() {
            out.string(key)?;
            data.write(out)?;
        }
        out.count(self.in_sync_allocation_ids.len())?;
        for (shard, ids) in self.in_sync_allocation_ids.iter() {
            out.vint(*shard)?;
            write_id_set(out, ids)?;
        }
        out.count(self.rollover_infos.len())?;
        for (_, info) in self.rollover_infos.iter() {
            info.write(out)?;
        }
        out.bool(self.system)?;
        write_context(out, self.context.as_ref())?;
        write_ingestion(out, self.ingestion_paused)?;
        self.split_shards.write(out)?;
        write_primary_terms(out, &self.primary_terms)
    }
}
