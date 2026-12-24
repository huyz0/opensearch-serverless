//! `ingest` and `search_pipeline`: the stored ingest and search pipelines,
//! and `stored_scripts`: the stored scripts and search templates.
//!
//! Ported from `server/src/main/java/org/opensearch/ingest/IngestMetadata.java`,
//! `ingest/PipelineConfiguration.java`, `search/pipeline/SearchPipelineMetadata.java`,
//! `search/pipeline/PipelineConfiguration.java`, `script/ScriptMetadata.java`
//! and `script/StoredScriptSource.java` at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::common::insert_unique;
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;
use crate::wire::generic::{GenericValue, read_map};

/// A stored pipeline (`PipelineConfiguration`): its definition stays the
/// bytes the user sent, in their media type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    /// The id.
    pub id: String,
    /// The definition, as sent.
    pub config: Vec<u8>,
    /// The definition's media type (`application/json`...).
    pub media_type: String,
}

/// An id, a bytes reference and a media type are at least three bytes.
const PIPELINE_MIN: usize = 3;

impl Pipeline {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            id: input.string("a pipeline's id")?,
            // ALLOC: the definition's bytes, bounded by the state's.
            config: input.bytes_reference("a pipeline's definition")?.to_vec(),
            media_type: input.string("a pipeline's media type")?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.id)?;
        out.bytes_reference(&self.config)?;
        Ok(out.string(&self.media_type)?)
    }
}

fn read_pipelines(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Map<String, Pipeline>, StateError> {
    let count = input.count(PIPELINE_MIN, what)?;
    let mut pipelines = Map::new();
    for _ in 0..count {
        let pipeline = Pipeline::read(input)?;
        insert_unique(&mut pipelines, pipeline.id.clone(), pipeline, what)?;
    }
    Ok(pipelines)
}

fn write_pipelines(
    out: &mut Output<'_>,
    pipelines: &Map<String, Pipeline>,
) -> Result<(), StateError> {
    out.count(pipelines.len())?;
    pipelines.iter().try_for_each(|(_, p)| p.write(out))
}

macro_rules! pipelines {
    ($(#[$doc:meta])* $ty:ident, $name:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Default)]
        pub struct $ty {
            /// The pipelines, by id.
            pub pipelines: Map<String, Pipeline>,
        }

        impl Value for $ty {
            const NAME: &'static str = $name;

            fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
                Ok(Self {
                    pipelines: read_pipelines(input, $name)?,
                })
            }

            fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
                write_pipelines(out, &self.pipelines)
            }
        }

        impl MapValue for $ty {
            type Entry = Pipeline;

            fn entries(&self) -> &Map<String, Pipeline> {
                &self.pipelines
            }

            fn from_entries(pipelines: Map<String, Pipeline>) -> Self {
                Self { pipelines }
            }

            fn read_entry(input: &mut Input<'_>) -> Result<Pipeline, StateError> {
                Pipeline::read(input)
            }

            fn write_entry(entry: &Pipeline, out: &mut Output<'_>) -> Result<(), StateError> {
                entry.write(out)
            }
        }
    };
}

pipelines!(
    /// `IngestMetadata`: the ingest pipelines.
    IngestPipelines,
    "ingest"
);

pipelines!(
    /// `SearchPipelineMetadata`: the search pipelines.
    SearchPipelines,
    "search_pipeline"
);

/// A stored script (`StoredScriptSource`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredScript {
    /// Its language (`painless`, `mustache`...).
    pub lang: String,
    /// Its source.
    pub source: String,
    /// Its options, a generic map of strings.
    pub options: GenericValue,
}

impl StoredScript {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            lang: input.string("a script's language")?,
            source: input.string("a script's source")?,
            options: read_map(input)?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.lang)?;
        out.string(&self.source)?;
        self.options.write(out)
    }
}

/// `ScriptMetadata`: the stored scripts, by id.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StoredScripts {
    /// The scripts, by id.
    pub scripts: Map<String, StoredScript>,
}

/// An id, a language, a source and an options map are at least four bytes.
const SCRIPT_MIN: usize = 4;

impl Value for StoredScripts {
    const NAME: &'static str = "stored_scripts";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        let count = input.count(SCRIPT_MIN, "stored scripts")?;
        let mut scripts = Map::new();
        for _ in 0..count {
            let id = input.string("a script's id")?;
            insert_unique(
                &mut scripts,
                id,
                StoredScript::read(input)?,
                "stored scripts",
            )?;
        }
        Ok(Self { scripts })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        out.count(self.scripts.len())?;
        for (id, script) in self.scripts.iter() {
            out.string(id)?;
            script.write(out)?;
        }
        Ok(())
    }
}

impl MapValue for StoredScripts {
    type Entry = StoredScript;

    fn entries(&self) -> &Map<String, StoredScript> {
        &self.scripts
    }

    fn from_entries(scripts: Map<String, StoredScript>) -> Self {
        Self { scripts }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<StoredScript, StateError> {
        StoredScript::read(input)
    }

    fn write_entry(entry: &StoredScript, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}
