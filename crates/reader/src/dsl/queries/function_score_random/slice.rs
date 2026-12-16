//! The hash a `slice` splits documents with: `random_score`'s per-document value of `_id` or a
//! number field, taken without the shard's salt so every shard of an index agrees.

use lucene_engine::function_score::{Function as Engine, Numeric, RandomField, mix};

use crate::failure::Failure;
use crate::lucene_query::QueryContext;
use crate::mapping::FieldType;

/// `SliceBuilder.toFilter`'s field checks, answered with the unsalted random function over the
/// field: `_id` always works, any other field must be a number or date with doc values.
pub fn build(
    cx: &QueryContext<'_>,
    seed: Option<i32>,
    field: Option<&str>,
) -> Result<Engine, Failure> {
    let salted_seed = mix(seed.unwrap_or(0), 0);
    let name = field.unwrap_or("_id");
    let random = |field: RandomField| Engine::Random { salted_seed, field };
    if name == "_id" {
        return Ok(random(RandomField::Id));
    }
    if name == "_uid" {
        return Err(refusal(
            // ALLOC: error path; one message.
            "Computing slices on the [_uid] field is illegal for 7.x indices, use [_id] instead"
                .to_owned(),
        ));
    }
    let Some(mapped) = cx.mapping.get(name) else {
        // ALLOC: error path; one message.
        return Err(refusal(format!("field {name} not found")));
    };
    let numeric = match &mapped.ty {
        FieldType::Int { .. } | FieldType::Long | FieldType::Date => Numeric::Long,
        FieldType::Double => Numeric::Double,
        FieldType::Float => Numeric::Float,
        FieldType::HalfFloat => Numeric::HalfFloat,
        // ALLOC: error path; one message.
        _ => return Err(refusal(format!("cannot load numeric doc values on {name}"))),
    };
    if !mapped.doc_values {
        // ALLOC: error path; one message.
        return Err(refusal(format!("cannot load numeric doc values on {name}")));
    }
    // ALLOC: one name a slice.
    Ok(random(RandomField::Numeric(name.to_owned(), numeric)))
}

fn refusal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}
