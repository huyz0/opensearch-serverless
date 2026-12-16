//! A document's term vectors computed from its source, as
//! `TermVectorsService.generateTermVectors` does for a field that stores
//! none: the source read against the mapping and each indexed field
//! inverted as indexing inverts it, so the terms, positions and offsets are
//! the ones the index holds.

use std::sync::Arc;

use lucene_codecs::field_infos::FieldInfo;
use lucene_index::index_writer::InvertedTerm;
use oss_ext::analyzer::Analyze;

use super::parts::leaf;
use super::{FieldNumbers, Indexer, Meta};
use crate::document;
use crate::mapping::{FieldType, Mapping, MappingError};

/// One field's terms in one document, in byte order.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldVector {
    /// The field's full name.
    pub field: String,
    /// Each distinct term once, with its frequency and, when the field
    /// indexes them, its positions and offsets.
    pub terms: Vec<InvertedTerm>,
}

impl Indexer {
    /// Inverts a field that indexes positions with offsets too, for term
    /// vectors computed from a source; never for a writer.
    #[must_use]
    fn with_offsets(mut self) -> Self {
        self.offsets = true;
        self
    }
}

/// Numbers fields in the order met and keeps their names.
#[derive(Default)]
struct Names(Vec<String>);

impl FieldNumbers for Names {
    fn number(&mut self, info: FieldInfo) -> Result<i32, String> {
        if let Some(at) = self.0.iter().position(|n| *n == info.name) {
            return i32::try_from(at).map_err(|e| e.to_string());
        }
        let at = i32::try_from(self.0.len()).map_err(|e| e.to_string())?;
        // ALLOC: one name a field the document indexes, bounded by the mapping's fields.
        self.0.push(info.name);
        Ok(at)
    }
}

/// The term vectors of the document `id` with `source`, read against
/// `mapping`, its pinned analyzers given by `modules`: one entry a `text` or
/// `keyword` field the document indexes, as stock's `isValidField` keeps
/// only string fields, in field-name order.
///
/// # Errors
///
/// The [`MappingError`] indexing the source would answer, or a field whose
/// analyzer is pinned and not given. `analysis` holds the analyzers the index
/// defines; a field that names one without it is refused.
pub fn term_vectors(
    mapping: &Mapping,
    id: &str,
    source: &[u8],
    modules: &[(String, Arc<dyn Analyze>)],
    analysis: Option<&Arc<super::custom::Registry>>,
) -> Result<Vec<FieldVector>, MappingError> {
    let parsed = document::parse(mapping, id, source)?;
    let mut indexer = Indexer::new().with_offsets();
    if let Some(registry) = analysis {
        indexer = indexer.with_analysis(Arc::clone(registry));
    }
    for (name, module) in modules {
        indexer = indexer.with_module(name, Arc::clone(module));
    }
    let mut names = Names::default();
    let meta = Meta {
        id,
        seq_no: 0,
        primary_term: 1,
        version: 1,
        source,
    };
    let used = parsed.grown.as_ref().unwrap_or(mapping);
    let built = indexer.document(&mut names, used, &parsed, &meta)?;
    // ALLOC: one entry an indexed field, bounded by the document's fields.
    let mut out: Vec<FieldVector> = built
        .fields
        .inverted
        .iter()
        .filter_map(|f| {
            let name = usize::try_from(f.field_number)
                .ok()
                .and_then(|i| names.0.get(i))?;
            let ty = leaf(used.root(), name)?.ty();
            if name.starts_with('_') || !matches!(ty, FieldType::Text | FieldType::Keyword) {
                return None;
            }
            let mut terms = f.terms.to_vec();
            terms.sort_by(|a, b| a.term.cmp(&b.term));
            Some(FieldVector {
                field: name.clone(),
                terms,
            })
        })
        .collect();
    out.sort_by(|a, b| a.field.cmp(&b.field));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_field_gives_its_analyzed_terms_and_a_keyword_one_term() {
        let mapping = Mapping::parse(
            br#"{"properties":{"t":{"type":"text"},"k":{"type":"keyword"},"n":{"type":"long"},"b":{"type":"boolean"}}}"#,
        )
        .expect("mapping");
        let got = term_vectors(
            &mapping,
            "1",
            br#"{"t":"The quick fox, the end","k":"A B","n":3,"b":true}"#,
            &[],
            None,
        )
        .expect("vectors");
        let fields: Vec<&str> = got.iter().map(|f| f.field.as_str()).collect();
        assert_eq!(fields, ["k", "t"]);
        let k = &got[0].terms;
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].term, b"A B");
        assert_eq!(
            (k[0].positions.as_slice(), k[0].offsets.as_slice()),
            (&[0][..], &[(0, 3)][..])
        );
        let t = &got[1].terms;
        let terms: Vec<&[u8]> = t.iter().map(|x| x.term.as_slice()).collect();
        assert_eq!(terms, [&b"end"[..], b"fox", b"quick", b"the"]);
        let the = &t[3];
        assert_eq!((the.freq, the.positions.as_slice()), (2, &[0, 3][..]));
        assert_eq!(the.offsets, [(0, 3), (15, 18)]);
    }

    #[test]
    fn a_source_the_mapping_refuses_is_refused() {
        let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"long"}}}"#).expect("mapping");
        assert!(term_vectors(&mapping, "1", br#"{"n":"x"}"#, &[], None).is_err());
    }
}
