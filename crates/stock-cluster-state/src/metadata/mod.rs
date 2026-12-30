//! Cluster metadata (`Metadata`): settings, indices, templates, customs,
//! in full and diff form.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/Metadata.java`
//! (`readFrom`, `writeTo`, `MetadataDiff`) at 3.10.0.

pub mod alias;
pub mod coordination;
pub mod index;
pub mod index_diff;
pub mod parts;
pub mod template;

use std::sync::Arc;

use oss_transport::stream::{Input, Output};

use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomDiff, CustomScope, CustomsCodec, read_customs, write_customs};
use crate::diff::{
    CompleteDiff, CompleteMapCodec, MapDiff, MapDiffCodec, read_string_key, write_string_key,
};
use crate::error::StateError;
use crate::map::Map;
use crate::wire::settings::Settings;

use self::coordination::CoordinationMetadata;
use self::index::IndexMetadata;
use self::index_diff::IndexMetadataDiff;
use self::parts::{StringMap, StringMapDiff};
use self::template::IndexTemplateMetadata;

const WHAT: &str = "metadata";

const TEMPLATES: CompleteMapCodec<IndexTemplateMetadata> = CompleteMapCodec {
    read: IndexTemplateMetadata::read,
    write: IndexTemplateMetadata::write,
};

/// Indices: values that change by [`IndexMetadataDiff`].
struct Indices;

impl MapDiffCodec<String, Arc<IndexMetadata>, IndexMetadataDiff> for Indices {
    fn read_key(&self, input: &mut Input<'_>) -> Result<String, StateError> {
        read_string_key(input)
    }
    fn write_key(&self, out: &mut Output<'_>, key: &String) -> Result<(), StateError> {
        write_string_key(out, key)
    }
    fn read_value(
        &self,
        input: &mut Input<'_>,
        _: &String,
    ) -> Result<Arc<IndexMetadata>, StateError> {
        IndexMetadata::read(input).map(Arc::new)
    }
    fn write_value(
        &self,
        out: &mut Output<'_>,
        value: &Arc<IndexMetadata>,
    ) -> Result<(), StateError> {
        value.write(out)
    }
    fn read_diff(
        &self,
        input: &mut Input<'_>,
        _: &String,
    ) -> Result<IndexMetadataDiff, StateError> {
        IndexMetadataDiff::read(input)
    }
    fn write_diff(&self, out: &mut Output<'_>, diff: &IndexMetadataDiff) -> Result<(), StateError> {
        diff.write(out)
    }
    fn apply(
        &self,
        diff: &IndexMetadataDiff,
        before: Option<&Arc<IndexMetadata>>,
    ) -> Result<Arc<IndexMetadata>, StateError> {
        let before = before
            .ok_or_else(|| StateError::mismatch(WHAT, "an index diff for a missing index"))?;
        diff.apply(before).map(Arc::new)
    }
}

/// `Metadata`.
#[derive(Debug, Clone, PartialEq)]
pub struct Metadata {
    /// The metadata version.
    pub version: i64,
    /// The cluster's uuid.
    pub cluster_uuid: String,
    /// Whether the uuid is committed.
    pub cluster_uuid_committed: bool,
    /// Terms and voting configurations.
    pub coordination: CoordinationMetadata,
    /// Transient cluster settings.
    pub transient_settings: Settings,
    /// Persistent cluster settings.
    pub persistent_settings: Settings,
    /// Hashes of consistent secure settings.
    pub hashes_of_consistent_settings: StringMap,
    /// Indices by name.
    pub indices: Map<String, Arc<IndexMetadata>>,
    /// Legacy templates by name.
    pub templates: Map<String, IndexTemplateMetadata>,
    /// `Metadata.Custom`s by name.
    pub customs: Map<String, Box<dyn Custom>>,
}

impl Metadata {
    /// `Metadata.readFrom`.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::UnknownCustom`] for a custom no
    /// codec decodes.
    pub fn read(input: &mut Input<'_>, ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        let version = input.long(WHAT)?;
        let cluster_uuid = input.string(WHAT)?;
        let cluster_uuid_committed = input.bool(WHAT)?;
        let coordination = CoordinationMetadata::read(input)?;
        let transient_settings = Settings::read(input)?;
        let persistent_settings = Settings::read(input)?;
        let hashes_of_consistent_settings = StringMap::read(input)?;
        let count = input.count(16, WHAT)?;
        let mut indices = Map::new();
        for _ in 0..count {
            let index = IndexMetadata::read(input)?;
            indices.insert(index.name.clone(), Arc::new(index));
        }
        let count = input.count(8, WHAT)?;
        let mut templates = Map::new();
        for _ in 0..count {
            let template = IndexTemplateMetadata::read(input)?;
            templates.insert(template.name.clone(), template);
        }
        Ok(Self {
            version,
            cluster_uuid,
            cluster_uuid_committed,
            coordination,
            transient_settings,
            persistent_settings,
            hashes_of_consistent_settings,
            indices,
            templates,
            customs: read_customs(input, CustomScope::Metadata, ctx)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        out.long(self.version)?;
        out.string(&self.cluster_uuid)?;
        out.bool(self.cluster_uuid_committed)?;
        self.coordination.write(out)?;
        self.transient_settings.write(out)?;
        self.persistent_settings.write(out)?;
        self.hashes_of_consistent_settings.write(out)?;
        out.count(self.indices.len())?;
        for (_, index) in self.indices.iter() {
            index.write(out)?;
        }
        out.count(self.templates.len())?;
        for (_, template) in self.templates.iter() {
            template.write(out)?;
        }
        write_customs(out, &self.customs, ctx)
    }
}

/// `MetadataDiff`.
#[derive(Debug, Clone)]
pub struct MetadataDiff {
    /// The cluster uuid after.
    pub cluster_uuid: String,
    /// Whether it is committed, after.
    pub cluster_uuid_committed: bool,
    /// The version after.
    pub version: i64,
    /// Coordination metadata after, whole.
    pub coordination: CoordinationMetadata,
    /// Transient settings after, whole.
    pub transient_settings: Settings,
    /// Persistent settings after, whole.
    pub persistent_settings: Settings,
    /// The change to the hashes of consistent settings.
    pub hashes_of_consistent_settings: StringMapDiff,
    /// Index changes.
    pub indices: MapDiff<String, Arc<IndexMetadata>, IndexMetadataDiff>,
    /// Template changes.
    pub templates: MapDiff<String, IndexTemplateMetadata, CompleteDiff<IndexTemplateMetadata>>,
    /// Custom changes.
    pub customs: MapDiff<String, Box<dyn Custom>, Box<dyn CustomDiff>>,
}

impl MetadataDiff {
    /// `new MetadataDiff(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`StateError::UnknownCustom`] for a custom no
    /// codec decodes.
    pub fn read(input: &mut Input<'_>, ctx: &WireCtx<'_>) -> Result<Self, StateError> {
        let customs = CustomsCodec {
            scope: CustomScope::Metadata,
            ctx,
        };
        Ok(Self {
            cluster_uuid: input.string(WHAT)?,
            cluster_uuid_committed: input.bool(WHAT)?,
            version: input.long(WHAT)?,
            coordination: CoordinationMetadata::read(input)?,
            transient_settings: Settings::read(input)?,
            persistent_settings: Settings::read(input)?,
            hashes_of_consistent_settings: StringMapDiff::read(input)?,
            indices: MapDiff::read(input, &Indices)?,
            templates: MapDiff::read(input, &TEMPLATES)?,
            customs: MapDiff::read(input, &customs)?,
        })
    }

    /// `writeTo`.
    ///
    /// # Errors
    ///
    /// As the stream writes.
    pub fn write(&self, out: &mut Output<'_>, ctx: &WireCtx<'_>) -> Result<(), StateError> {
        out.string(&self.cluster_uuid)?;
        out.bool(self.cluster_uuid_committed)?;
        out.long(self.version)?;
        self.coordination.write(out)?;
        self.transient_settings.write(out)?;
        self.persistent_settings.write(out)?;
        self.hashes_of_consistent_settings.write(out)?;
        self.indices.write(out, &Indices)?;
        self.templates.write(out, &TEMPLATES)?;
        let customs = CustomsCodec {
            scope: CustomScope::Metadata,
            ctx,
        };
        self.customs.write(out, &customs)
    }

    /// The metadata after, from the one before.
    ///
    /// # Errors
    ///
    /// [`StateError::DiffMismatch`] when a part does not apply.
    pub fn apply(&self, before: &Metadata, ctx: &WireCtx<'_>) -> Result<Metadata, StateError> {
        let customs = CustomsCodec {
            scope: CustomScope::Metadata,
            ctx,
        };
        Ok(Metadata {
            version: self.version,
            cluster_uuid: self.cluster_uuid.clone(),
            cluster_uuid_committed: self.cluster_uuid_committed,
            coordination: self.coordination.clone(),
            transient_settings: self.transient_settings.clone(),
            persistent_settings: self.persistent_settings.clone(),
            hashes_of_consistent_settings: self
                .hashes_of_consistent_settings
                .apply(&before.hashes_of_consistent_settings),
            indices: self.indices.apply(&before.indices, &Indices)?,
            templates: self.templates.apply(&before.templates, &TEMPLATES)?,
            customs: self.customs.apply(&before.customs, &customs)?,
        })
    }
}
