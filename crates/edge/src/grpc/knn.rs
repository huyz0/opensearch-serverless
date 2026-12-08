//! Stock `KnnQuery` translation; semantic validation stays in the REST k-NN parser.

use prost_reflect::{DynamicMessage, Value};
use serde_json::{Map, Value as Json};

use super::fields::Fields;
use super::query::{number, query};
use super::status::{INVALID_ARGUMENT, Status};

pub(super) fn knn(msg: &DynamicMessage, path: &str) -> Result<Json, Status> {
    let mut f = Fields::new(msg, path);
    let field = f.string("field").filter(|s| !s.is_empty()).ok_or_else(|| {
        // ALLOC: one field path, bounded by the decoded request.
        Status::new(INVALID_ARGUMENT, format!("{}.field is required", path))
    })?;
    // ALLOC: vector components and parameters within the charged `grpc_max_message` request.
    let mut vector = Vec::new();
    for v in f.repeated("vector") {
        if let Value::F32(n) = v {
            vector.push(number(f64::from(*n))?);
        }
    }
    let mut out = Map::new();
    // ALLOC: one parameter object within the charged `grpc_max_message` request.
    out.insert("vector".to_owned(), Json::Array(vector));
    if let Some(k) = f.int("k") {
        out.insert("k".to_owned(), Json::from(k));
    }
    for name in ["min_score", "max_distance", "boost"] {
        if let Some(n) = f.float(name) {
            // ALLOC: one parameter name within the charged `grpc_max_message` request.
            out.insert(name.to_owned(), number(n)?);
        }
    }
    if let Some(filter) = f.message("filter") {
        // ALLOC: one filter within the charged `grpc_max_message` request.
        out.insert("filter".to_owned(), query(filter, &f.at("filter"))?);
    }
    if let Some(rescore) = f.message("rescore") {
        // ALLOC: one rescore object within the charged `grpc_max_message` request.
        out.insert("rescore".to_owned(), rescore_of(rescore, &f.at("rescore"))?);
    }
    if let Some(expand) = f.boolean("expand_nested_docs") {
        // ALLOC: one parameter within the charged `grpc_max_message` request.
        out.insert("expand_nested_docs".to_owned(), Json::Bool(expand));
    }
    f.finish()?;
    let mut keyed = Map::new();
    // ALLOC: one field name within the charged `grpc_max_message` request.
    keyed.insert(field.to_owned(), Json::Object(out));
    Ok(Json::Object(keyed))
}

fn rescore_of(msg: &DynamicMessage, path: &str) -> Result<Json, Status> {
    let mut f = Fields::new(msg, path);
    let mut out = f.boolean("enable").map(Json::Bool);
    if let Some(context) = f.message("context") {
        let mut c = Fields::new(context, &f.at("context"));
        let mut object = Map::new();
        if let Some(n) = c.float("oversample_factor") {
            // ALLOC: one parameter within the charged `grpc_max_message` request.
            object.insert("oversample_factor".to_owned(), number(n)?);
        }
        c.finish()?;
        out = Some(Json::Object(object));
    }
    f.finish()?;
    out.ok_or_else(|| {
        // ALLOC: one field path within the charged `grpc_max_message` request.
        Status::new(INVALID_ARGUMENT, format!("{path} needs enable or context"))
    })
}

/// Only query containers and bool clause lists can contain k-NN in the covered grammar.
pub(super) fn contains_knn(query: &Json) -> bool {
    query.get("knn").is_some()
        || ["must", "filter", "should", "must_not"]
            .iter()
            .any(|clause| {
                query["bool"][clause]
                    .as_array()
                    .is_some_and(|queries| queries.iter().any(contains_knn))
            })
}
