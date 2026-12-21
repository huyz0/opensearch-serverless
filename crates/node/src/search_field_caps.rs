//! `GET|POST /{index}/_field_caps?fields=`: which fields indices map.
//!
//! Ported from `RestFieldCapabilitiesAction` and `FieldCapabilitiesResponse`
//! (server/src/main/java/org/opensearch/action/fieldcaps/) at OpenSearch
//! 3.10.0 for concrete index names and the `fields` parameter. Each index is
//! opened as a search opens it and its mapping's leaf fields are read from
//! the open shard.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_doc::mapping::json::write_str;
use oss_doc::mapping::{FieldType, Mapping, Value};
use oss_rest::{Exception, JSON, Meta, Method, Request, Response, RestError, RouteError, Router};

use super::{Answer, SearchService, index_options, record_body, send};
use crate::route_util::simple_match;

/// Validate wildcard modes even though this route requires named indices.
const FIELD_CAPS_PARAMS: &[&str] = &[
    "fields",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "include_unmapped",
];

/// The routes of `_field_caps`: on named indices by GET and POST, and the
/// index-less forms, which answer the refusal.
pub(super) fn routes<S: BlobStore + 'static>(
    router: Router,
    service: Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for method in [Method::Get, Method::Post] {
        for path in ["/{index}/_field_caps", "/_field_caps"] {
            let service = Arc::clone(&service);
            router = router.route(
                method,
                path,
                FIELD_CAPS_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    service.handle_field_caps(req, resp)
                },
            )?;
        }
    }
    Ok(router)
}

/// Field, then type, then each index that has it (its position) with what it says.
type Merged<'a> = BTreeMap<&'a str, BTreeMap<&'a str, Vec<(usize, &'a Cap)>>>;

/// What one index says of one field.
struct Cap {
    ty: &'static str,
    searchable: bool,
    aggregatable: bool,
}

fn flag(leaf: &oss_doc::mapping::Leaf, name: &str) -> bool {
    matches!(
        leaf.get(name),
        Some(Value::Bool(true) | Value::Explicit(true, _))
    )
}

fn caps_of(mapping: &Mapping, patterns: &[&str]) -> BTreeMap<String, Cap> {
    let mut out = BTreeMap::new();
    let leaves = mapping.leaves();
    for (name, leaf) in &leaves {
        if !patterns.iter().any(|p| simple_match(p, name)) {
            continue;
        }
        // An alias reports its target's capabilities, as stock does.
        let leaf = match leaf.ty() {
            FieldType::Alias => leaf
                .get("path")
                .and_then(Value::text)
                .and_then(|path| leaves.iter().find(|(n, _)| n == path))
                .map_or(*leaf, |(_, target)| *target),
            _ => *leaf,
        };
        let ty = leaf.ty();
        let aggregatable = match ty {
            FieldType::Text => flag(leaf, "fielddata"),
            // Its doc values hold the trigram index: no sort or aggregation reads them.
            FieldType::Wildcard => false,
            _ => flag(leaf, "doc_values"),
        };
        // ALLOC: one entry a matching field, at most the mapping's field limit.
        out.insert(
            name.clone(),
            Cap {
                ty: leaf.type_name(),
                searchable: ty == FieldType::Wildcard || flag(leaf, "index"),
                aggregatable,
            },
        );
    }
    out
}

/// What an index without a field says of it, under `include_unmapped`.
static UNMAPPED: Cap = Cap {
    ty: "unmapped",
    searchable: false,
    aggregatable: false,
};

fn refusal(reason: &str) -> RestError {
    RestError::illegal_argument(format!("{reason} is not supported by this node yet"))
}

/// The answer for `indices` and the capabilities each reported; with
/// `unmapped`, a field some of them lack also lists those under the type
/// `unmapped`, as `TransportFieldCapabilitiesAction.addUnmappedFields` does.
fn render(indices: &[String], per_index: &[BTreeMap<String, Cap>], unmapped: bool) -> String {
    // field -> type -> (index position, cap)
    let mut merged: Merged<'_> = BTreeMap::new();
    for (at, caps) in per_index.iter().enumerate() {
        for (name, cap) in caps {
            merged
                .entry(name)
                .or_default()
                .entry(cap.ty)
                .or_default()
                .push((at, cap));
        }
    }
    if unmapped {
        for (name, types) in &mut merged {
            // ALLOC: one entry an index lacking the field, bounded by the indices.
            let lacking: Vec<(usize, &Cap)> = (0..per_index.len())
                .filter(|at| per_index.get(*at).is_some_and(|c| !c.contains_key(*name)))
                .map(|at| (at, &UNMAPPED))
                .collect();
            if !lacking.is_empty() {
                types.insert(UNMAPPED.ty, lacking);
            }
        }
    }
    let names = |picked: &mut dyn Iterator<Item = usize>| {
        let list: Vec<String> = picked
            .filter_map(|at| indices.get(at))
            .map(|n| {
                let mut q = String::new();
                write_str(&mut q, n);
                q
            })
            .collect();
        list.join(",")
    };
    // ALLOC: the response, bounded by fields times indices.
    let mut out = format!(
        "{{\"indices\":[{}],\"fields\":{{",
        names(&mut (0..indices.len()))
    );
    for (i, (field, types)) in merged.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_str(&mut out, field);
        out.push_str(":{");
        let several = types.len() > 1;
        for (j, (ty, entries)) in types.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let searchable = entries.iter().all(|(_, c)| c.searchable);
            let aggregatable = entries.iter().all(|(_, c)| c.aggregatable);
            let _ = write!(
                out,
                "\"{ty}\":{{\"type\":\"{ty}\",\"searchable\":{searchable},\"aggregatable\":{aggregatable}"
            );
            if several {
                let _ = write!(
                    out,
                    ",\"indices\":[{}]",
                    names(&mut entries.iter().map(|(at, _)| *at))
                );
            }
            if !searchable && entries.iter().any(|(_, c)| c.searchable) {
                let _ = write!(
                    out,
                    ",\"non_searchable_indices\":[{}]",
                    names(
                        &mut entries
                            .iter()
                            .filter(|(_, c)| !c.searchable)
                            .map(|(at, _)| *at)
                    )
                );
            }
            if !aggregatable && entries.iter().any(|(_, c)| c.aggregatable) {
                let _ = write!(
                    out,
                    ",\"non_aggregatable_indices\":[{}]",
                    names(
                        &mut entries
                            .iter()
                            .filter(|(_, c)| !c.aggregatable)
                            .map(|(at, _)| *at)
                    )
                );
            }
            out.push('}');
        }
        out.push('}');
    }
    out.push_str("}}");
    out
}

/// `IndexNotFoundException((String) null)` over the names asked, which
/// `allow_no_indices=false` raises once no index is left.
fn no_indices(asked: &str) -> RestError {
    RestError::exception(
        404,
        // ALLOC: error path; one message and the names.
        Exception::new("index_not_found_exception", "no such index [null]")
            .with_meta("resource.type", Meta::Str("index_expression".to_owned()))
            .with_meta("resource.id", Meta::Str(asked.to_owned()))
            .with_meta("index_uuid", Meta::Str("_na_".to_owned()))
            .with_meta("index", Meta::Str("null".to_owned())),
    )
}

/// Only constant filters can be decided without visiting additional shards.
/// Consume the entire object so an unsupported clause cannot broaden a result.
fn matches_index(rec: &oss_reader::dsl::Recorder) -> Result<bool, RestError> {
    use oss_reader::dsl::tokens::Kind::{EndObject, FieldName, StartObject};
    let invalid = || RestError::illegal_argument("expected a single [index_filter] query object");
    let mut p = rec.parser();
    if p.next_token() != Some(StartObject) {
        return Err(invalid());
    }
    match p.next_token() {
        // The REST tokenizer already rejects data after the root value.
        Some(EndObject) => return Ok(true),
        Some(FieldName) if p.text() == "index_filter" => {}
        Some(FieldName) => {
            return Err(RestError::illegal_argument(format!(
                "request does not support [{}]",
                p.text()
            )));
        }
        _ => return Err(invalid()),
    }
    if p.next_token() != Some(StartObject) || p.next_token() != Some(FieldName) {
        return Err(invalid());
    }
    // One bool clause only. No recursion, arrays or implicit ignored siblings.
    let wrapped = p.text() == "bool";
    let prohibited = if wrapped {
        if p.next_token() != Some(StartObject) || p.next_token() != Some(FieldName) {
            return Err(invalid());
        }
        let prohibited = match p.text() {
            "must_not" => true,
            "filter" | "must" | "should" => false,
            _ => return Err(invalid()),
        };
        if p.next_token() != Some(StartObject) || p.next_token() != Some(FieldName) {
            return Err(invalid());
        }
        prohibited
    } else {
        false
    };
    let matches = match p.text() {
        "match_all" => true,
        "match_none" => false,
        _ => return Err(refusal("a nonconstant _field_caps index_filter")),
    };
    for kind in [StartObject, EndObject, EndObject, EndObject] {
        if p.next_token() != Some(kind) {
            return Err(invalid());
        }
    }
    if wrapped && (p.next_token() != Some(EndObject) || p.next_token() != Some(EndObject)) {
        return Err(invalid());
    }
    // Stock can_match retains a purely negative bool even for match_all.
    Ok(prohibited || matches)
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Handles one `_field_caps`.
    pub fn handle_field_caps(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let Some(asked) = req.path_param("index") else {
            return Err(refusal("_field_caps without an index"));
        };
        let fields = req.param("fields").unwrap_or_default();
        // ALLOC: one borrowed slice per nonempty selector in the bounded URL.
        let mut patterns: Vec<_> = fields.split(',').filter(|p| !p.is_empty()).collect();
        if patterns.is_empty() {
            return Err(RestError::illegal_argument(
                "specified fields can't be null or empty",
            ));
        }
        patterns.sort_unstable();
        patterns.dedup();
        index_options::expansion(req.param("expand_wildcards").as_deref())?;
        let ignore_missing = index_options::flag(req, "ignore_unavailable", false)?;
        let allow_none = index_options::flag(req, "allow_no_indices", true)?;
        let unmapped = match req.param("include_unmapped").as_deref() {
            Some(s) if !s.is_empty() && s.chars().all(index_options::java_whitespace) => false,
            raw => super::multi::parse_flag(raw)?,
        };
        let matches = if req.body().is_done() {
            true
        } else {
            match record_body(req) {
                // Chunked or compressed framing can carry zero decoded bytes.
                Ok(_) if !req.body().has_read_content() => true,
                Ok(rec) => matches_index(&rec)?,
                Err(Answer::Rest(e)) => return Err(e),
                Err(Answer::Search(e)) => return send(resp, &e),
            }
        };
        let indices: Vec<String> = asked.split(',').map(str::to_owned).collect();
        if indices
            .iter()
            .any(|i| i.is_empty() || i == "_all" || i.contains('*'))
        {
            return Err(refusal(
                "a pattern, _all or an empty name as the index of _field_caps",
            ));
        }
        // An alias is its indexes; the answer names them.
        let mut indices = self.expand_names(indices.iter().map(String::as_str))?;
        if ignore_missing {
            indices = self.skip_unavailable(indices)?;
        }
        // The answer lists the indices by name, as `TransportFieldCapabilitiesAction.merge` sorts them.
        indices.sort_unstable();
        // `IndexNameExpressionResolver`: no index left fails unless allowed.
        if indices.is_empty() && !allow_none {
            return Err(no_indices(&asked));
        }
        let mut per_index = Vec::new();
        for index in &indices {
            let held = match self.open_shard(index, 0, false) {
                Ok(held) => held,
                Err(Answer::Rest(e)) => return Err(e),
                Err(Answer::Search(e)) => return send(resp, &e),
            };
            // Preserve the ordinary missing-index error even for match_none.
            if !matches {
                continue;
            }
            let json = held.shard.meta.mapping.json();
            let mapping = if json.is_empty() {
                Mapping::default()
            } else {
                // ALLOC: one mapping a call, bounded by the descriptor's mapping text.
                Mapping::from_descriptor(Some(json)).map_err(|e| {
                    RestError::exception(
                        500,
                        Exception::new("mapper_parsing_exception", e.to_string()),
                    )
                })?
            };
            per_index.push(caps_of(&mapping, &patterns));
        }
        let body = render(if matches { &indices } else { &[] }, &per_index, unmapped);
        resp.send(200, JSON, body.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(ty: &'static str) -> BTreeMap<String, Cap> {
        let mut caps = BTreeMap::new();
        caps.insert(
            "year".to_owned(),
            Cap {
                ty,
                searchable: true,
                aggregatable: true,
            },
        );
        caps
    }

    #[test]
    fn a_field_two_indices_type_differently_lists_each_type_after_a_comma() {
        let out = render(
            &["a".to_owned(), "b".to_owned()],
            &[cap("integer"), cap("long")],
            false,
        );
        assert_eq!(
            out,
            concat!(
                r#"{"indices":["a","b"],"fields":{"year":{"#,
                r#""integer":{"type":"integer","searchable":true,"aggregatable":true,"indices":["a"]},"#,
                r#""long":{"type":"long","searchable":true,"aggregatable":true,"indices":["b"]}}}}"#,
            )
        );
    }

    #[test]
    fn a_field_of_one_type_has_no_leading_comma() {
        let out = render(&["a".to_owned()], &[cap("long")], false);
        assert_eq!(
            out,
            concat!(
                r#"{"indices":["a"],"fields":{"year":{"#,
                r#""long":{"type":"long","searchable":true,"aggregatable":true}}}}"#,
            )
        );
    }

    #[test]
    fn include_unmapped_lists_the_indices_lacking_a_field_as_unmapped() {
        let indices = ["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let per_index = [cap("long"), BTreeMap::new(), cap("long")];
        assert_eq!(
            render(&indices, &per_index, true),
            concat!(
                r#"{"indices":["a","b","c"],"fields":{"year":{"#,
                r#""long":{"type":"long","searchable":true,"aggregatable":true,"indices":["a","c"]},"#,
                r#""unmapped":{"type":"unmapped","searchable":false,"aggregatable":false,"indices":["b"]}}}}"#,
            )
        );
        // Without it, or with every index mapping the field, no `unmapped`.
        assert!(!render(&indices, &per_index, false).contains("unmapped"));
        assert!(!render(&indices[..1], &per_index[..1], true).contains("unmapped"));
    }
}
