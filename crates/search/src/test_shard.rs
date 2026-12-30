//! Shards for unit tests: a testkit index opened from memory, as a shard of
//! a kind whose files are in a `ByteBuffersDirectory` and whose index
//! metadata is a plain map. The search code runs over it as over a shard
//! read from the bucket (oss-reader's `kind_tests` holds the two to the same answers).

use std::collections::BTreeMap;
use std::sync::Arc;

use lucene_search::directory_reader::DirectoryReader;
use lucene_store::{ByteBuffersDirectory, DataOutput, Directory};
use oss_testkit::index::{Spec, lucene_files, mapping};
use oss_types::settings::Source;

use crate::custom_analysis::Defined;
use crate::kind::{IndexInfo, SearchShard, ShardKind, apply_query_cache};
use crate::shared_mapping::SharedMapping;

/// Index metadata kept in memory.
#[derive(Clone)]
pub(crate) struct Plain {
    /// The index's uuid: `<name>-uuid`, as the testkit's descriptor names it.
    pub(crate) uuid: String,
    /// The index's fields.
    pub(crate) mapping: Arc<SharedMapping>,
    /// The analyzers the index defines.
    pub(crate) analysis: Defined,
    /// The index's settings, by dotted key.
    pub(crate) settings: BTreeMap<String, String>,
}

impl IndexInfo for Plain {
    fn uuid(&self) -> &str {
        &self.uuid
    }

    fn mapping(&self) -> &Arc<SharedMapping> {
        &self.mapping
    }

    fn analysis(&self) -> &Defined {
        &self.analysis
    }

    fn settings(&self) -> &dyn Source {
        &self.settings
    }
}

/// A shard whose files are in memory.
pub(crate) struct Memory;

impl ShardKind for Memory {
    type Directory = ByteBuffersDirectory;
    type Meta = Plain;

    fn stages_disk_hnsw(_: &ByteBuffersDirectory) -> bool {
        false
    }
}

/// A shard a unit test searches.
pub(crate) type TestShard = SearchShard<Memory>;

/// Shard 0 of `spec`'s index, with its mapping and no settings.
pub(crate) fn open(spec: &Spec) -> TestShard {
    open_with(spec, &mapping(spec), &[])
}

/// Shard 0 of `spec`'s index with the mapping `mapping_json` and the index
/// settings `settings`.
pub(crate) fn open_with(spec: &Spec, mapping_json: &str, settings: &[(&str, &str)]) -> TestShard {
    let directory = ByteBuffersDirectory::new();
    for (name, bytes) in lucene_files(spec) {
        let mut out = directory.create_output(&name).expect("creates");
        out.write_bytes(&bytes);
        out.close().expect("closes");
    }
    open_directory(&spec.name, directory, mapping_json, settings)
}

/// Shard 0 of the index a test wrote into `directory` itself, named `name`.
pub(crate) fn open_directory(
    name: &str,
    directory: ByteBuffersDirectory,
    mapping_json: &str,
    settings: &[(&str, &str)],
) -> TestShard {
    // ALLOC: test only; the uuid, the mapping and the settings of one test index.
    let meta = Plain {
        uuid: format!("{name}-uuid"),
        mapping: Arc::new(SharedMapping::from_json(mapping_json).expect("mapping")),
        analysis: Defined::default(),
        settings: settings
            .iter()
            // ALLOC: test only; the few settings a test gives.
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
    };
    let reader = DirectoryReader::open(&directory)
        .and_then(|r| r.soft_deletes_wrapper("__soft_deletes"))
        .expect("opens");
    apply_query_cache(&reader, &meta);
    SearchShard {
        directory: Arc::new(directory),
        reader,
        meta,
        shard: 0,
    }
}
