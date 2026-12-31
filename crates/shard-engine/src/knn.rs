//! The engine of a shard whose mapping has `knn_vector` fields: the k-NN
//! plugin's codec over the selected stored-field codec, with the vector fields listed as
//! derived, so the plugin and the reader here put a vector back into
//! `_source` (`KNN1040Codec`, `KNN10010DerivedSourceStoredFieldsFormat`).

use std::sync::Arc;

use lucene_codecs::codec::{
    BestCompressionLucene104Codec, DefaultLucene104Codec, Lucene104Codec, NamedLucene104Codec,
    ZstdLucene104Codec,
};
use lucene_codecs::stored_fields::ZstdMode;
use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::derived_source::{DERIVED_VECTOR_FIELDS, NESTED_DERIVED_VECTOR_FIELDS};
use lucene_store::Directory;

use oss_doc::mapping::Mapping;

/// The codec name a k-NN index's segments record.
pub const KNN_CODEC: &str = "KNN1040Codec";
/// The `.si` attribute naming the codec whose stored fields a k-NN segment
/// holds.
pub const KNN_DELEGATE_CODEC_ATTRIBUTE: &str = "knn_delegate_stored_fields_codec_key";

/// Stored-field compression for newly written segments.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StoredFieldsCodec {
    /// Lucene's default LZ4 format.
    #[default]
    Default,
    /// Lucene's best-compression DEFLATE format.
    BestCompression,
    /// OpenSearch's Zstd format with a dictionary per chunk.
    Zstd,
    /// OpenSearch's Zstd format without a dictionary.
    ZstdNoDict,
}

/// The index settings that control a writer's segment format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriterFormat {
    /// Compression of stored fields.
    pub stored_fields: StoredFieldsCodec,
    /// Whether new vector fields use an ANN graph.
    pub index_knn: bool,
    /// `index.knn.advanced.approximate_threshold` for stock faiss fields:
    /// fewer vectors than this in a flushed or merged segment, or any under
    /// a negative value, write no native index and are searched exactly.
    pub stock_faiss_build_threshold: i32,
}

impl Default for WriterFormat {
    fn default() -> Self {
        Self {
            stored_fields: StoredFieldsCodec::Default,
            index_knn: true,
            stock_faiss_build_threshold: 0,
        }
    }
}

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

/// A shard's index writer over `dir`, taking explicit documents, and whether
/// the documents it is handed must carry a derived `_source`: true when
/// `mapping` has a `knn_vector` field, whose writer records the k-NN codec
/// and lists those fields in every segment it flushes or merges.
///
/// # Errors
///
/// The engine's message when the writer does not open.
pub fn open_writer<'d>(
    dir: &'d dyn Directory,
    mapping: &Mapping,
) -> Result<(IndexWriter<'d>, bool), String> {
    open_writer_with_codec(dir, mapping, StoredFieldsCodec::Default)
}

/// Opens an index writer using the index's stored-field codec.
///
/// # Errors
///
/// The engine's message when the writer or its codec does not open.
pub fn open_writer_with_codec<'d>(
    dir: &'d dyn Directory,
    mapping: &Mapping,
    compression: StoredFieldsCodec,
) -> Result<(IndexWriter<'d>, bool), String> {
    open_writer_with_format(
        dir,
        mapping,
        WriterFormat {
            stored_fields: compression,
            ..WriterFormat::default()
        },
    )
}

/// Opens an index writer using its stored-field and vector format settings.
///
/// # Errors
///
/// The engine's message when the writer or its codec does not open.
pub fn open_writer_with_format<'d>(
    dir: &'d dyn Directory,
    mapping: &Mapping,
    format: WriterFormat,
) -> Result<(IndexWriter<'d>, bool), String> {
    // OpenSearch's default level for both custom-codecs formats.
    const LEVEL: i32 = 3;
    let zstd = |mode| -> Result<Arc<dyn Lucene104Codec>, String> {
        // ALLOC: error path; one message.
        let codec = ZstdLucene104Codec::new(mode).map_err(|e| e.to_string())?;
        // ALLOC: one codec once a shard opens.
        Ok(Arc::new(codec))
    };
    let delegate: Option<Arc<dyn Lucene104Codec>> = match format.stored_fields {
        StoredFieldsCodec::Default => None,
        // ALLOC: one codec once a shard opens.
        StoredFieldsCodec::BestCompression => Some(Arc::new(BestCompressionLucene104Codec)),
        StoredFieldsCodec::Zstd => Some(zstd(ZstdMode::zstd(LEVEL))?),
        StoredFieldsCodec::ZstdNoDict => Some(zstd(ZstdMode::zstd_no_dict(LEVEL))?),
    };
    // ALLOC: one name a vector field, once a shard open.
    let mut vectors = mapping.knn_fields();
    // ALLOC: one name a nested vector field, once a shard open.
    let mut nested = mapping.nested_knn_fields();
    if !format.index_knn {
        // ALLOC: one key per exact-only field, bounded by the mapping's field limit.
        let exact: std::collections::BTreeSet<_> = mapping
            .leaves()
            .into_iter()
            .filter(|(_, field)| field.uses_exact_knn_values(format.index_knn))
            .map(|(name, _)| name)
            // ALLOC: the exact-only vector names for this mapping.
            .collect();
        vectors.retain(|name| !exact.contains(name));
        nested.retain(|name| !exact.contains(name));
    }
    vectors.retain(|f| !nested.contains(f));
    let knn = !vectors.is_empty() || !nested.is_empty();
    let name = if knn {
        KNN_CODEC
    } else {
        delegate.as_ref().map_or("Lucene104", |codec| codec.name())
    };
    // ALLOC: the engine's writer, once a shard open; its message on a failed open.
    let mut writer =
        IndexWriter::open(dir, Vec::new(), name, VERSION).map_err(|e| e.to_string())?;
    writer.set_stock_faiss_build_threshold(format.stock_faiss_build_threshold);
    if knn {
        // ALLOC: one codec, once a shard open.
        let delegate = delegate.unwrap_or_else(|| Arc::new(DefaultLucene104Codec));
        writer.set_segment_attribute(KNN_DELEGATE_CODEC_ATTRIBUTE, delegate.name());
        // ALLOC: one codec, once a shard open; its message on a failure.
        let codec = NamedLucene104Codec::new(KNN_CODEC, delegate);
        writer
            .set_codec(Some(Arc::new(codec)))
            // ALLOC: error path; one message.
            .map_err(|e| e.to_string())?;
        // ALLOC: two attribute names, once a shard open.
        writer.set_merge_union_attributes(vec![
            DERIVED_VECTOR_FIELDS.to_owned(),
            NESTED_DERIVED_VECTOR_FIELDS.to_owned(),
        ]);
        let mut sorted = vectors;
        sorted.sort();
        for field in &sorted {
            writer.add_segment_list_value(DERIVED_VECTOR_FIELDS, field);
        }
        let mut nested = nested;
        nested.sort();
        for field in &nested {
            writer.add_segment_list_value(NESTED_DERIVED_VECTOR_FIELDS, field);
        }
    } else if let Some(codec) = delegate {
        // ALLOC: error path; one message.
        writer.set_codec(Some(codec)).map_err(|e| e.to_string())?;
    }
    // A reopened writer routes a `wildcard` field's merges to the trigram format its
    // segments record, so a merge before any new document does not rewrite it as
    // plain binary doc values and drop the index.
    if mapping.has_wildcard() {
        // ALLOC: one field list, once a shard open; its message on a failed read.
        let fields = writer.segment_fields().map_err(|e| e.to_string())?;
        lucene_engine::writer_blob::restore_substring_formats(&mut writer, &fields);
    }
    // ALLOC: error path; one message.
    writer
        .enable_explicit_documents()
        .map_err(|e| e.to_string())?;
    Ok((writer, knn))
}
