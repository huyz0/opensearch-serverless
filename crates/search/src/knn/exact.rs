//! Exact script scoring over the stock big-endian float doc values.

use std::sync::Arc;

use lucene_search::directory_reader::SegmentReader;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::function::FunctionScoreQuery;
use lucene_search::reader::BinaryDocValues;
use lucene_search::reader::doc_values::get_binary;
use lucene_search::reader::segment::{LocalFixedBinaryColumn, LocalFixedBinaryCursor};
use lucene_search::values_source::{
    BoxDoubleValues, DoubleValues, DoubleValuesSource, ValuesContext,
};
use lucene_search::{Clause, Error, Result};

use super::exact_score::{Stored, magnitude_squared, score};
use crate::dsl::queries::knn::{Knn, Mode, ScriptSpace};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, build, match_all};
use crate::mapping::{KnnField, Space};

pub(super) fn check_storage(knn: &Knn, field: KnnField) -> std::result::Result<(), Failure> {
    match (field.exact_only, knn.script_space) {
        (true, None) => {
            // ALLOC: error path; one message.
            Err(super::illegal(format!(
                "Field '{}' is not built for ANN search.",
                knn.field
            )))
        }
        (false, Some(ScriptSpace::L2)) if field.space == Space::L2 => Ok(()),
        (false, Some(ScriptSpace::L2)) => {
            // ALLOC: error path; one message.
            Err(super::illegal(format!(
                "[script_score] the [knn_score] script's [space_type] is not the space of [{}], which is [{}]",
                knn.field,
                field.space.name()
            )))
        }
        (false, Some(_)) => Err(super::illegal(
            "[script_score] [knn_score] on an ANN field supports only [l2]".into(),
        )),
        // Java names the data types it takes in a set's unordered text.
        // ALLOC: error path; one message.
        (true, Some(space)) if field.binary => Err(super::illegal(format!(
            "Incompatible field_type for {} space. The data type should be [FLOAT, BYTE, HALF_FLOAT] but got BINARY",
            script_space_name(space)
        ))),
        (true, Some(ScriptSpace::Cosine)) if knn.vector.iter().all(|&value| value == 0.0) => Err(
            super::illegal("zero vector is not supported when space type is [cosinesimil]".into()),
        ),
        _ => Ok(()),
    }
}

/// The name the plugin's scoring space gives itself in its messages.
fn script_space_name(space: ScriptSpace) -> &'static str {
    match space {
        ScriptSpace::L2 => "l2",
        ScriptSpace::L1 => "l1",
        ScriptSpace::LInf => "l-inf",
        ScriptSpace::Cosine => "cosine",
        ScriptSpace::InnerProduct => "innerproduct",
    }
}

pub(super) fn query(
    knn: &Knn,
    field: KnnField,
    cx: &QueryContext<'_>,
    scope: Option<&str>,
) -> std::result::Result<Clause, Failure> {
    let space = knn.script_space.expect("checked exact script space");
    let mut filter = match &knn.filter {
        Some(query) => build(query, cx)?,
        None => match_all(cx),
    };
    if let Some(path) = scope.filter(|_| cx.mapping.nested_parent(&knn.field).is_some()) {
        filter = super::nested::Parents::of(cx.mapping, path).children_of(filter);
    }
    // ALLOC: a name and one copy of the query vector, bounded by the request.
    let source = ExactScore {
        field: Arc::from(knn.field.as_str()),
        vector: Arc::from(knn.vector.as_slice()),
        query_norm: magnitude_squared(&knn.vector),
        space,
        stored: Stored::of(field),
    };
    let floor = match knn.mode {
        Mode::MinScore(floor) => floor,
        _ => 0.0,
    };
    Ok(floored(filter, Arc::new(source), floor))
}

/// `query` scored by `source`, keeping the documents whose boosted score
/// reaches a `knn_score` script's `min_score`, as Java's `MinScoreScorer`
/// does: scores are never below 0, so a floor at or under 0 keeps all, and a
/// NaN floor keeps none.
pub(super) fn floored(query: Clause, source: Arc<dyn DoubleValuesSource>, floor: f32) -> Clause {
    let query = FunctionScoreQuery::new(query, source);
    let query = if floor > 0.0 || floor.is_nan() {
        query.with_min_score(floor)
    } else {
        query
    };
    // ALLOC: one query and its score source.
    Clause::Extended(Box::new(ExtendedQuery::FunctionScore(query)))
}

struct ExactScore {
    field: Arc<str>,
    vector: Arc<[f32]>,
    query_norm: f32,
    space: ScriptSpace,
    stored: Stored,
}

impl DoubleValuesSource for ExactScore {
    fn get_values<'c>(
        &self,
        cx: &ValuesContext<'c>,
        leaf: usize,
        _scores: Option<BoxDoubleValues<'c>>,
    ) -> Result<BoxDoubleValues<'c>> {
        let reader = cx.reader(leaf)?;
        // ALLOC: one scorer per leaf. A leaf with no scored hits never opens its values.
        Ok(Box::new(ExactValues {
            reader,
            field: Arc::clone(&self.field),
            values: None,
            vector: Arc::clone(&self.vector),
            query_norm: self.query_norm,
            space: self.space,
            stored: self.stored,
            present: false,
            doc: 0,
        }))
    }

    fn needs_scores(&self) -> bool {
        false
    }

    fn is_cacheable(&self, _cx: &ValuesContext<'_>, _leaf: usize) -> bool {
        false
    }

    fn describe(&self) -> String {
        // ALLOC: one query description bounded by the query vector and field.
        format!(
            "knn_score({},{:?},{:?},{:?})",
            self.field, self.space, self.stored, self.vector
        )
    }
}

self_cell::self_cell! {
    struct LocalCursor {
        owner: LocalFixedBinaryColumn,
        #[covariant]
        dependent: LocalFixedBinaryCursor,
    }
}

enum BinaryValues<'a> {
    Local(LocalCursor),
    Reader(Box<dyn BinaryDocValues + 'a>),
}

impl BinaryValues<'_> {
    fn advance_exact(&mut self, doc: i32) -> Result<bool> {
        match self {
            Self::Local(cursor) => cursor.with_dependent_mut(|_, values| values.advance_exact(doc)),
            Self::Reader(values) => values.advance_exact(doc),
        }
    }

    fn binary_value(&self) -> &[u8] {
        match self {
            Self::Local(cursor) => cursor.borrow_dependent().binary_value(),
            Self::Reader(values) => values.binary_value(),
        }
    }
}

struct ExactValues<'a> {
    reader: &'a SegmentReader,
    field: Arc<str>,
    values: Option<BinaryValues<'a>>,
    vector: Arc<[f32]>,
    query_norm: f32,
    space: ScriptSpace,
    stored: Stored,
    present: bool,
    doc: i32,
}

impl DoubleValues for ExactValues<'_> {
    fn advance_exact(&mut self, doc: i32) -> Result<bool> {
        if self.values.is_none() {
            let values = match self.reader.local_fixed_binary_column(&self.field)? {
                // ALLOC: one local column lease and cursor per leaf with scored hits.
                Some(column) => {
                    BinaryValues::Local(LocalCursor::new(column, |column| column.cursor()))
                }
                None => BinaryValues::Reader(get_binary(self.reader, &self.field)?),
            };
            self.values = Some(values);
        }
        self.doc = doc;
        self.present = self
            .values
            .as_mut()
            .expect("values were opened")
            .advance_exact(doc)?;
        // The stock script gives a zero score to a matching document
        // that has no vector.
        Ok(true)
    }

    fn double_value(&mut self) -> Result<f64> {
        if !self.present {
            return Ok(0.0);
        }
        let bytes = self
            .values
            .as_ref()
            .expect("a matching vector has open values")
            .binary_value();
        // A half float field written before its values were half floats
        // holds floats.
        let stored = match self.stored {
            Stored::HalfFloat if bytes.len() == Stored::Float.len(self.vector.len()) => {
                Stored::Float
            }
            stored => stored,
        };
        if bytes.len() != stored.len(self.vector.len()) {
            // ALLOC: error path; one message.
            return Err(Error::IllegalState(
                "invalid length for a binary vector value".to_owned(),
            ));
        }
        let value = score(&self.vector, bytes, self.query_norm, self.space, stored);
        // `ScriptScoreQuery`'s check of every script value: a byte cosine
        // over a zero vector is NaN.
        if value.is_nan() || value < 0.0 {
            // ALLOC: error path; one message.
            return Err(Error::IllegalArgument(format!(
                "script_score script returned an invalid score [{value}] for doc [{}]. Must be a non-negative score!",
                self.doc
            )));
        }
        Ok(f64::from(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_scores_match_the_stock_float_space_formulas() {
        let q = [1.0f32, 0.0];
        let bytes: Vec<u8> = [2.0f32, 2.0]
            .into_iter()
            .flat_map(f32::to_be_bytes)
            .collect();
        for (space, expected) in [
            (ScriptSpace::L2, 0.166_666_67f32),
            (ScriptSpace::L1, 0.25),
            (ScriptSpace::LInf, 0.333_333_34),
            (ScriptSpace::Cosine, 0.853_553_4),
            (ScriptSpace::InnerProduct, 3.0),
        ] {
            assert_eq!(
                score(&q, &bytes, magnitude_squared(&q), space, Stored::Float).to_bits(),
                expected.to_bits(),
                "{space:?}"
            );
        }
    }

    #[test]
    fn an_unused_exact_scorer_leaves_its_column_unopened() {
        use lucene_index::document::{BinaryDocValuesField, Document};
        use lucene_index::index_writer::IndexWriter;
        use lucene_index::segment_info::LuceneVersion;
        use lucene_search::directory_reader::DirectoryReader;
        use lucene_search::index_searcher::IndexSearcher;
        use lucene_store::ByteBuffersDirectory;

        let dir = ByteBuffersDirectory::new();
        let mut writer = IndexWriter::open(
            &dir,
            Vec::new(),
            "Lucene104",
            LuceneVersion {
                major: 10,
                minor: 4,
                bugfix: 0,
            },
        )
        .unwrap();
        for width in [4, 8] {
            let mut doc = Document::new();
            doc.add(BinaryDocValuesField::new("v", vec![0; width]));
            writer.add_fields_document(&doc).unwrap();
        }
        writer.commit().unwrap();
        let reader = DirectoryReader::open(&dir).unwrap();
        let segments = reader.open_segments().unwrap();
        let leaves = segments.as_open_segments();
        let searcher = IndexSearcher::new(&leaves, &[None]).unwrap();
        let context = ValuesContext::new(&searcher);
        let source = ExactScore {
            field: Arc::from("v"),
            vector: Arc::from([1.0]),
            query_norm: 1.0,
            space: ScriptSpace::L2,
            stored: Stored::Float,
        };
        let mut values = source.get_values(&context, 0, None).unwrap();
        let error = values.advance_exact(0).unwrap_err();
        assert!(error.to_string().contains("plain binary doc values"));
    }

    #[test]
    fn a_half_float_field_holding_floats_still_reads() {
        use lucene_index::document::{BinaryDocValuesField, Document};
        use lucene_index::index_writer::IndexWriter;
        use lucene_index::segment_info::LuceneVersion;
        use lucene_search::directory_reader::DirectoryReader;
        use lucene_search::index_searcher::IndexSearcher;
        use lucene_store::ByteBuffersDirectory;

        let dir = ByteBuffersDirectory::new();
        let version = LuceneVersion {
            major: 10,
            minor: 4,
            bugfix: 0,
        };
        let mut writer = IndexWriter::open(&dir, Vec::new(), "Lucene104", version).unwrap();
        // [1, 0] as floats, as a half float field was written before; then as half floats.
        for bytes in [vec![0x3f, 0x80, 0, 0, 0, 0, 0, 0], vec![0x00, 0x3c, 0, 0]] {
            let mut doc = Document::new();
            doc.add(BinaryDocValuesField::new("v", bytes));
            writer.add_fields_document(&doc).unwrap();
            // One segment each: a segment of both widths is refused.
            writer.commit().unwrap();
        }
        let reader = DirectoryReader::open(&dir).unwrap();
        let segments = reader.open_segments().unwrap();
        let leaves = segments.as_open_segments();
        let searcher = IndexSearcher::new(&leaves, &[None, None]).unwrap();
        let context = ValuesContext::new(&searcher);
        let source = ExactScore {
            field: Arc::from("v"),
            vector: Arc::from([1.0, 0.0]),
            query_norm: 1.0,
            space: ScriptSpace::L2,
            stored: Stored::HalfFloat,
        };
        for leaf in [0, 1] {
            let mut values = source.get_values(&context, leaf, None).unwrap();
            assert!(values.advance_exact(0).unwrap());
            assert_eq!(values.double_value().unwrap(), 1.0, "leaf {leaf}");
        }
    }

    #[test]
    fn exact_scoring_reads_the_wal_overlay_and_masks_replaced_vectors() {
        use lucene_index::index_writer::IndexWriter;
        use lucene_index::segment_info::LuceneVersion;
        use lucene_search::directory_reader::DirectoryReader;
        use lucene_search::index_searcher::IndexSearcher;
        use lucene_search::query::{BooleanQuery, MatchAllDocsQuery};
        use lucene_store::ByteBuffersDirectory;
        use oss_doc::document;
        use oss_doc::lucene::{Indexer, Meta};
        use oss_doc::mapping::Mapping;

        use crate::overlay::{
            Masks, Overlay, candidate_ids, combine, find_copies, local_checkpoint,
        };
        use crate::test_write::Write;

        const MAPPING: &str =
            r#"{"properties":{"v":{"type":"knn_vector","dimension":2,"doc_values":true}}}"#;
        let mapping = Mapping::from_descriptor(Some(MAPPING)).unwrap();
        let dir = ByteBuffersDirectory::new();
        let mut writer = IndexWriter::open(
            &dir,
            Vec::new(),
            "Lucene104",
            LuceneVersion {
                major: 10,
                minor: 4,
                bugfix: 0,
            },
        )
        .unwrap();
        writer.enable_explicit_documents().unwrap();
        let mut indexer = Indexer::new().with_exact_knn();
        for (id, source, seq_no) in [
            ("replace", br#"{"v":[1,0]}"#.as_slice(), 1),
            ("delete", br#"{"v":[1,0]}"#.as_slice(), 2),
            ("keep", br#"{"v":[2,0]}"#.as_slice(), 3),
        ] {
            let parsed = document::parse(&mapping, id, source).unwrap();
            let meta = Meta {
                id,
                seq_no,
                primary_term: 1,
                version: 1,
                source,
            };
            let (document, vectors) = indexer
                .document_with_vectors(&mut writer, &mapping, &parsed, &meta, None)
                .unwrap();
            assert!(vectors.is_empty());
            writer.add_explicit_documents(vec![document]).unwrap();
        }
        writer.commit().unwrap();
        let commit = DirectoryReader::open(&dir).unwrap();

        let records = [
            Write::index("replace", r#"{"v":[3,0]}"#, 4, 1, 2),
            Write::deletion("delete", 5, 1, 2),
        ];
        let checkpoint = local_checkpoint(&commit);
        let ids = candidate_ids(&records, checkpoint).unwrap();
        let found = find_copies(&commit, &ids).unwrap();
        let overlay = Overlay::build_over_for_index(
            &mapping,
            &records,
            checkpoint,
            4 << 20,
            &found,
            &[],
            (false, None),
        )
        .unwrap();
        let copies = find_copies(&commit, overlay.ids()).unwrap();
        let masks = Masks::new(&commit, overlay.hidden(&copies));
        let committed = commit.open_segments().unwrap();
        let tail = overlay.reader().unwrap().open_segments().unwrap();
        let segments = combine(&committed, &masks, Some(&tail), commit.max_doc());
        let norms = vec![None; segments.len()];
        let searcher = IndexSearcher::new(&segments, &norms).unwrap();
        let source = ExactScore {
            field: Arc::from("v"),
            vector: Arc::from([1.0, 0.0]),
            query_norm: 1.0,
            space: ScriptSpace::L2,
            stored: Stored::Float,
        };
        let query = BooleanQuery {
            must: vec![Clause::Extended(Box::new(ExtendedQuery::FunctionScore(
                FunctionScoreQuery::new(
                    Clause::MatchAllDocs(MatchAllDocsQuery::new(i32::MAX)),
                    Arc::new(source),
                ),
            )))],
            ..BooleanQuery::default()
        };
        let results = searcher.search(&query, 4).unwrap();
        let scores: Vec<_> = results
            .score_docs
            .iter()
            .map(|hit| hit.score.to_bits())
            .collect();
        assert_eq!(scores, [0.5f32.to_bits(), 0.2f32.to_bits()]);
    }
}
