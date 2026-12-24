//! The diff of one index's metadata (`IndexMetadataDiff`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/IndexMetadata.java`
//! (`IndexMetadataDiff`) at 3.10.0. Versions, settings, state, context,
//! ingestion status and primary terms travel whole; mappings, aliases,
//! custom data, in-sync ids and rollover infos as map diffs; the split
//! record as a complete diff.

use oss_transport::stream::{Input, Output};

use crate::diff::{
    CompleteDiff, CompleteMapCodec, MapDiff, MapDiffCodec, read_int_key, read_string_key,
    write_int_key, write_string_key,
};
use crate::error::StateError;
use crate::map::{Map, Set};
use crate::metadata::alias::AliasMetadata;
use crate::metadata::index::{
    IndexMetadata, read_context, read_id_set, read_ingestion, read_primary_terms, read_state,
    write_context, write_id_set, write_ingestion, write_primary_terms,
};
use crate::metadata::parts::{
    Context, MappingMetadata, RolloverInfo, SplitShardsMetadata, StringMap, StringMapDiff,
};
use crate::wire::settings::Settings;

const WHAT: &str = "an index metadata diff";

const MAPPINGS: CompleteMapCodec<MappingMetadata> = CompleteMapCodec {
    read: MappingMetadata::read,
    write: MappingMetadata::write,
};
const ALIASES: CompleteMapCodec<AliasMetadata> = CompleteMapCodec {
    read: AliasMetadata::read,
    write: AliasMetadata::write,
};
const ROLLOVERS: CompleteMapCodec<RolloverInfo> = CompleteMapCodec {
    read: RolloverInfo::read,
    write: RolloverInfo::write,
};

/// Custom data: string maps that change by [`StringMapDiff`].
struct CustomData;

impl MapDiffCodec<String, StringMap, StringMapDiff> for CustomData {
    fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
        read_string_key(input)
    }
    fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
        write_string_key(out, key)
    }
    fn read_value(&self, input: &mut Input<'_>, _: &String) -> Result<StringMap, StateError> {
        StringMap::read(input)
    }
    fn write_value(&self, out: &mut Output<'_>, value: &StringMap) -> Result<(), StateError> {
        value.write(out)
    }
    fn read_diff(&self, input: &mut Input<'_>, _: &String) -> Result<StringMapDiff, StateError> {
        StringMapDiff::read(input)
    }
    fn write_diff(&self, out: &mut Output<'_>, diff: &StringMapDiff) -> Result<(), StateError> {
        diff.write(out)
    }
    fn apply(
        &self,
        diff: &StringMapDiff,
        before: Option<&StringMap>,
    ) -> Result<StringMap, StateError> {
        let before = before
            .ok_or_else(|| StateError::mismatch(WHAT, "custom data diff for a missing key"))?;
        Ok(diff.apply(before))
    }
}

/// In-sync allocation ids: int keys (four bytes, see [`read_int_key`]),
/// string sets that change only by upsert.
struct InSync;

impl MapDiffCodec<i32, Set<String>, ()> for InSync {
    fn read_key(&self, input: &mut Input<'_>) -> Result<i32, StateError> {
        read_int_key(input)
    }
    fn write_key(&self, out: &mut Output<'_>, key: &i32) -> Result<(), StateError> {
        write_int_key(out, *key)
    }
    fn read_value(&self, input: &mut Input<'_>, _: &i32) -> Result<Set<String>, StateError> {
        read_id_set(input)
    }
    fn write_value(&self, out: &mut Output<'_>, value: &Set<String>) -> Result<(), StateError> {
        write_id_set(out, value)
    }
    fn read_diff(&self, _: &mut Input<'_>, _: &i32) -> Result<(), StateError> {
        Err(StateError::malformed(
            WHAT,
            "in-sync ids change only by upsert",
        ))
    }
    fn write_diff(&self, _: &mut Output<'_>, (): &()) -> Result<(), StateError> {
        Err(StateError::malformed(
            WHAT,
            "in-sync ids change only by upsert",
        ))
    }
    fn apply(&self, (): &(), _: Option<&Set<String>>) -> Result<Set<String>, StateError> {
        Err(StateError::malformed(
            WHAT,
            "in-sync ids change only by upsert",
        ))
    }
}

/// `IndexMetadataDiff`.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexMetadataDiff {
    /// The index name.
    pub name: String,
    /// The routing shard count after.
    pub routing_num_shards: i32,
    /// The metadata version after.
    pub version: i64,
    /// The mapping version after.
    pub mapping_version: i64,
    /// The settings version after.
    pub settings_version: i64,
    /// The aliases version after.
    pub aliases_version: i64,
    /// The state after.
    pub state: u8,
    /// The settings after, whole.
    pub settings: Settings,
    /// Mapping changes.
    pub mappings: MapDiff<String, MappingMetadata, CompleteDiff<MappingMetadata>>,
    /// Alias changes.
    pub aliases: MapDiff<String, AliasMetadata, CompleteDiff<AliasMetadata>>,
    /// Custom data changes.
    pub custom_data: MapDiff<String, StringMap, StringMapDiff>,
    /// In-sync allocation id changes.
    pub in_sync_allocation_ids: MapDiff<i32, Set<String>, ()>,
    /// Rollover info changes.
    pub rollover_infos: MapDiff<String, RolloverInfo, CompleteDiff<RolloverInfo>>,
    /// Whether it is a system index, after.
    pub system: bool,
    /// The context after.
    pub context: Option<Context>,
    /// The ingestion status after.
    pub ingestion_paused: Option<bool>,
    /// The split record's change.
    pub split_shards: CompleteDiff<SplitShardsMetadata>,
    /// Primary terms after, whole.
    pub primary_terms: Map<i32, i64>,
}

impl IndexMetadataDiff {
    /// `new IndexMetadataDiff(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            name: input.string(WHAT)?,
            routing_num_shards: input.int(WHAT)?,
            version: input.long(WHAT)?,
            mapping_version: input.vlong(WHAT)?,
            settings_version: input.vlong(WHAT)?,
            aliases_version: input.vlong(WHAT)?,
            state: read_state(input)?,
            settings: Settings::read(input)?,
            mappings: MapDiff::read(input, &MAPPINGS)?,
            aliases: MapDiff::read(input, &ALIASES)?,
            custom_data: MapDiff::read(input, &CustomData)?,
            in_sync_allocation_ids: MapDiff::read(input, &InSync)?,
            rollover_infos: MapDiff::read(input, &ROLLOVERS)?,
            system: input.bool(WHAT)?,
            context: read_context(input)?,
            ingestion_paused: read_ingestion(input)?,
            split_shards: CompleteDiff::read(input, SplitShardsMetadata::read)?,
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
        out.int(self.routing_num_shards)?;
        out.long(self.version)?;
        out.vlong(self.mapping_version)?;
        out.vlong(self.settings_version)?;
        out.vlong(self.aliases_version)?;
        out.byte(self.state)?;
        self.settings.write(out)?;
        self.mappings.write(out, &MAPPINGS)?;
        self.aliases.write(out, &ALIASES)?;
        self.custom_data.write(out, &CustomData)?;
        self.in_sync_allocation_ids.write(out, &InSync)?;
        self.rollover_infos.write(out, &ROLLOVERS)?;
        out.bool(self.system)?;
        write_context(out, self.context.as_ref())?;
        write_ingestion(out, self.ingestion_paused)?;
        self.split_shards.write(out, |o, s| s.write(o))?;
        write_primary_terms(out, &self.primary_terms)
    }

    /// The index metadata after, from the one before (`apply`).
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when a part does not apply.
    pub fn apply(&self, before: &IndexMetadata) -> Result<IndexMetadata, StateError> {
        Ok(IndexMetadata {
            name: self.name.clone(),
            version: self.version,
            mapping_version: self.mapping_version,
            settings_version: self.settings_version,
            aliases_version: self.aliases_version,
            routing_num_shards: self.routing_num_shards,
            state: self.state,
            settings: self.settings.clone(),
            mappings: self.mappings.apply(&before.mappings, &MAPPINGS)?,
            aliases: self.aliases.apply(&before.aliases, &ALIASES)?,
            custom_data: self.custom_data.apply(&before.custom_data, &CustomData)?,
            in_sync_allocation_ids: self
                .in_sync_allocation_ids
                .apply(&before.in_sync_allocation_ids, &InSync)?,
            rollover_infos: self
                .rollover_infos
                .apply(&before.rollover_infos, &ROLLOVERS)?,
            system: self.system,
            context: self.context.clone(),
            ingestion_paused: self.ingestion_paused,
            split_shards: self.split_shards.apply(&before.split_shards),
            primary_terms: self.primary_terms.clone(),
        })
    }
}

#[cfg(test)]
#[path = "index_diff_tests.rs"]
mod tests;
