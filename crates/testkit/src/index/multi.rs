//! The multi-valued `long` field `mv` of a [`Spec::with_multi_values`] index.

use lucene_codecs::field_infos::{DocValuesSkipIndexType, DocValuesType, FieldInfo};
use lucene_codecs::stored_fields::{FieldValue, StoredField};
use lucene_index::index_writer::{ExplicitDocument, IndexWriter};

use super::{Spec, sortable, vector_number};

/// The field's number: the first after the text fields; geo points, nested
/// objects and vectors are not combined with it.
fn number(spec: &Spec) -> i32 {
    vector_number(spec)
}

/// Document `i`'s two values of `mv`: `i % 10` and `1000 + i`, so a range
/// on the small values matches documents whose other value is far outside it.
pub fn doc_multi(i: usize) -> [i64; 2] {
    let i = i64::try_from(i).expect("fits");
    [i % 10, 1000 + i]
}

/// The field's mapping, when `spec` has it.
pub(super) fn mapping(spec: &Spec, out: &mut String) {
    if spec.multi {
        out.push_str(r#","mv":{"type":"long"}"#);
    }
}

/// Document `i`'s values in its `_source`.
pub(super) fn source(spec: &Spec, i: usize, out: &mut String) {
    if spec.multi {
        let [a, b] = doc_multi(i);
        out.push_str(&format!(r#","mv":[{a},{b}]"#));
    }
}

/// Registers the field with the writer.
pub(super) fn register(w: &mut IndexWriter<'_>, spec: &Spec) {
    if spec.multi {
        assert!(
            !spec.geo && spec.nested == 0 && spec.vectors.is_none(),
            "a multi-valued index holds no geo points, nested objects or vectors"
        );
        w.register_field(
            FieldInfo::new("mv", number(spec))
                .with_points(1, 1, 8)
                .with_doc_values(
                    DocValuesType::SortedNumeric,
                    DocValuesSkipIndexType::None,
                    -1,
                ),
        )
        .expect("mv");
    }
}

/// Adds document `i`'s points and doc values, as the writer indexes a `long` array.
pub(super) fn fields(spec: &Spec, i: usize, doc: &mut ExplicitDocument) {
    if spec.multi {
        for value in doc_multi(i) {
            doc.fields.doc_values.push(StoredField {
                field_number: number(spec),
                value: FieldValue::Long(value),
            });
            doc.fields.points.push(StoredField {
                field_number: number(spec),
                value: FieldValue::Binary(sortable(value)),
            });
        }
    }
}
