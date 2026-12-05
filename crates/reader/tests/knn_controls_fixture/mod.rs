//! A valid tiny/high-connectivity codec graph, independent of flush heuristics.
//! Fresh flushes normally omit tiny graphs; readers still accept this codec shape.

use lucene_codecs::{
    field_infos::VectorEncoding,
    hnsw::{HnswGraphBuilder, UpdateableVectorScorer, VectorScorer},
    hnsw_vectors::{HnswVectorsField, HnswVectorsReader, META_CODEC, write_hnsw_vectors},
};
use lucene_store::codec_util;
use oss_testkit::index::{Spec, spec_vector};

struct Scorer {
    rows: Vec<Vec<f32>>,
    query: usize,
}
impl VectorScorer for Scorer {
    fn score(&mut self, node: i32) -> lucene_codecs::vectors::Result<f32> {
        let other = usize::try_from(node).unwrap();
        let distance: f32 = self.rows[self.query]
            .iter()
            .zip(&self.rows[other])
            .map(|(a, b)| (a - b).powi(2))
            .sum();
        Ok(1.0 / (1.0 + distance))
    }
    fn max_ord(&self) -> i32 {
        i32::try_from(self.rows.len()).unwrap()
    }
}
impl UpdateableVectorScorer for Scorer {
    fn set_scoring_ordinal(&mut self, ord: i32) -> lucene_codecs::vectors::Result<()> {
        self.query = usize::try_from(ord).unwrap();
        Ok(())
    }
}

pub fn force_graph(blobs: &mut [(String, Vec<u8>)], spec: &Spec) {
    let meta = blobs
        .iter()
        .position(|(name, _)| name.ends_with(".vem"))
        .unwrap();
    let index = blobs
        .iter()
        .position(|(name, _)| name.ends_with(".vex"))
        .unwrap();
    let old = &blobs[meta].1;
    let start = codec_util::header_length(META_CODEC);
    let end = start.checked_add(codec_util::ID_LENGTH).unwrap();
    let id: [u8; codec_util::ID_LENGTH] = old[start..end].try_into().unwrap();
    let suffix_start = end.checked_add(1).unwrap();
    let suffix_end = suffix_start.checked_add(usize::from(old[end])).unwrap();
    let suffix = std::str::from_utf8(&old[suffix_start..suffix_end]).unwrap();
    let old_reader = HnswVectorsReader::open(old, &blobs[index].1, &id, suffix).unwrap();
    let field = &old_reader.fields()[0];
    let rows: Vec<_> = (0..spec.docs)
        .filter_map(|i| spec_vector(spec, i))
        .collect();
    assert_eq!(i32::try_from(rows.len()).unwrap(), field.size);
    let graph = HnswGraphBuilder::new(Scorer { rows, query: 0 }, 512, 32, 42)
        .unwrap()
        .build(field.size)
        .unwrap();
    let (new_index, new_meta) = write_hnsw_vectors(
        &[HnswVectorsField {
            field_number: field.field_number,
            encoding: VectorEncoding::Float32,
            similarity: field.similarity,
            dimension: field.dimension,
            count: field.size,
            graph: Some(&graph),
            m: 512,
        }],
        &id,
        suffix,
    )
    .unwrap();
    blobs[meta].1 = new_meta;
    blobs[index].1 = new_index;
    let lengths: Vec<_> = blobs
        .iter()
        .filter(|(name, _)| name.contains("/t=1/"))
        .map(|(name, bytes)| (name.rsplit('/').next().unwrap().to_owned(), bytes.len()))
        .collect();
    let manifest = blobs
        .iter_mut()
        .find(|(name, _)| name.ends_with("/manifest"))
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&manifest.1[8..]).unwrap();
    for (name, len) in lengths {
        value["lengths"][name] = serde_json::json!(len);
    }
    manifest.1.truncate(8);
    manifest
        .1
        .extend_from_slice(&serde_json::to_vec(&value).unwrap());
}
