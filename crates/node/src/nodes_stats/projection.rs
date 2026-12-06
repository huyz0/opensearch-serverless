//! Parses stock Nodes Stats metric and submetric selections.

use std::collections::BTreeSet;
use std::io::Write;

use oss_rest::{Request, RestError};

use super::METRICS;

pub(super) struct Projection<'a> {
    nodes: &'a str,
    indices: &'a str,
    all_nodes: bool,
    all_indices: bool,
}

impl<'a> Projection<'a> {
    pub(super) fn new(
        path: &str,
        metrics: Option<&'a str>,
        index_metric: Option<&'a str>,
    ) -> Result<Self, RestError> {
        let nodes = metrics.unwrap_or("_all");
        let indices = index_metric.unwrap_or("_all");
        let all_nodes = contains(nodes, "_all");
        if all_nodes {
            if fields(nodes).any(|name| name != "_all") {
                // ALLOC: one error with the path and metric parameter.
                return Err(RestError::illegal_argument(format!(
                    "request [{path}] contains _all and individual metrics [{nodes}]"
                )));
            }
            if index_metric.is_some() {
                return Err(inapplicable(path, indices, "all stats requested"));
            }
        } else {
            validate(path, nodes, "metric", METRICS.iter().copied())?;
            if contains(nodes, "indices") {
                if !only_all(indices) {
                    validate(
                        path,
                        indices,
                        "index metric",
                        INDEX_SECTIONS.iter().map(|(flag, _, _)| *flag),
                    )?;
                }
            } else if contains(nodes, "caches") {
                if !contains(indices, "_all") {
                    validate(
                        path,
                        indices,
                        "cache type",
                        std::iter::once("request_cache"),
                    )?;
                }
            } else if index_metric.is_some() {
                return Err(inapplicable(path, indices, "indices stats not requested"));
            }
        }
        Ok(Self {
            nodes,
            indices,
            all_nodes,
            all_indices: only_all(indices),
        })
    }

    pub(super) fn has(&self, name: &str) -> bool {
        self.all_nodes || contains(self.nodes, name)
    }

    pub(super) fn validate_params(&self, req: &Request<'_>) -> Result<(), RestError> {
        let fielddata = self.includes_index("fielddata");
        let completion = self.includes_index("completion");
        let segments = self.includes_index("segments");
        let files = self.has("file_cache");
        let mut excluded = [""; 6];
        let mut used = 0usize;
        for (key, allowed) in [
            ("fields", fielddata || completion),
            ("fielddata_fields", fielddata),
            ("completion_fields", completion),
            ("groups", self.includes_index("search")),
            ("include_segment_file_sizes", segments),
            ("detailed", files),
        ] {
            if !allowed {
                if let Some(slot) = excluded.get_mut(used) {
                    *slot = key;
                }
                used = used.saturating_add(1);
            }
        }
        req.check_query_params(excluded.get(..used).unwrap_or_default())?;
        for name in [
            "include_segment_file_sizes",
            "include_all",
            "top",
            "detailed",
        ] {
            match req.param(name).as_deref() {
                None | Some("" | "true" | "false") => {}
                Some(value) => {
                    // ALLOC: a validation exception with the bounded incoming boolean.
                    return Err(RestError::illegal_argument(format!(
                        "Failed to parse value [{value}] as only [true] or [false] are allowed."
                    )));
                }
            }
        }
        Ok(())
    }

    fn includes_index(&self, flag: &str) -> bool {
        self.has("indices") && (self.all_indices || contains(self.indices, flag))
    }

    pub(super) fn write_indices(&self, out: &mut impl Write) -> std::io::Result<()> {
        if !self.has("indices") || fields(self.indices).next().is_none() {
            return Ok(());
        }
        out.write_all(b",\"indices\":{")?;
        let mut separator = "";
        for (flag, section, value) in INDEX_SECTIONS {
            if self.all_indices || contains(self.indices, flag) {
                write!(out, "{separator}\"{section}\":{value}")?;
                separator = ",";
            }
        }
        write!(out, "{separator}\"status_counter\":{STATUS_COUNTERS}}}")
    }

    pub(super) fn write_caches(&self, out: &mut impl Write) -> std::io::Result<()> {
        let shows_request_cache = self.all_indices
            || (!self.has("indices")
                && (contains(self.indices, "_all") || contains(self.indices, "request_cache")));
        let cache = if shows_request_cache {
            REQUEST_CACHE
        } else {
            "{}"
        };
        write!(out, ",\"caches\":{cache}")
    }
}

fn fields(text: &str) -> impl Iterator<Item = &str> {
    text.split(',')
        .map(|s| s.trim_matches(|c| c <= '\u{20}'))
        .filter(|s| !s.is_empty())
}

fn contains(text: &str, key: &str) -> bool {
    fields(text).any(|field| field == key)
}

fn only_all(text: &str) -> bool {
    contains(text, "_all") && fields(text).all(|name| name == "_all")
}

fn inapplicable(path: &str, index: &str, reason: &str) -> RestError {
    // ALLOC: one bounded error including the path and submetric parameter.
    RestError::illegal_argument(format!(
        "request [{path}] contains index metrics [{index}] but {reason}"
    ))
}

fn validate<'a>(
    path: &str,
    value: &str,
    category: &str,
    known: impl Iterator<Item = &'a str> + Clone,
) -> Result<(), RestError> {
    // ALLOC: only unknown names, borrowing the bounded input.
    let unknown: BTreeSet<_> = fields(value)
        .filter(|key| !known.clone().any(|candidate| candidate == *key))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(oss_rest::unrecognized_names(
        path, category, &unknown, known,
    ))
}

// Values for the local compatibility counters without corresponding measurements.
const INDEX_SECTIONS: &[(&str, &str, &str)] = &[
    ("docs", "docs", r#"{"count":0,"deleted":0}"#),
    (
        "store",
        "store",
        r#"{"size_in_bytes":0,"reserved_in_bytes":0}"#,
    ),
    (
        "indexing",
        "indexing",
        r#"{"index_total":0,"index_time_in_millis":0,"index_current":0,"index_failed":0,"delete_total":0,"delete_time_in_millis":0,"delete_current":0,"noop_update_total":0,"is_throttled":false,"throttle_time_in_millis":0}"#,
    ),
    (
        "get",
        "get",
        r#"{"total":0,"time_in_millis":0,"exists_total":0,"exists_time_in_millis":0,"missing_total":0,"missing_time_in_millis":0,"current":0}"#,
    ),
    (
        "search",
        "search",
        r#"{"open_contexts":0,"query_total":0,"query_time_in_millis":0,"query_current":0,"fetch_total":0,"fetch_time_in_millis":0,"fetch_current":0,"scroll_total":0,"scroll_time_in_millis":0,"scroll_current":0,"suggest_total":0,"suggest_time_in_millis":0,"suggest_current":0}"#,
    ),
    (
        "merge",
        "merges",
        r#"{"current":0,"current_docs":0,"current_size_in_bytes":0,"total":0,"total_time_in_millis":0,"total_docs":0,"total_size_in_bytes":0}"#,
    ),
    (
        "refresh",
        "refresh",
        r#"{"total":0,"total_time_in_millis":0,"external_total":0,"external_total_time_in_millis":0,"listeners":0}"#,
    ),
    (
        "flush",
        "flush",
        r#"{"total":0,"periodic":0,"total_time_in_millis":0}"#,
    ),
    (
        "warmer",
        "warmer",
        r#"{"current":0,"total":0,"total_time_in_millis":0}"#,
    ),
    (
        "query_cache",
        "query_cache",
        r#"{"memory_size_in_bytes":0,"total_count":0,"hit_count":0,"miss_count":0,"cache_size":0,"cache_count":0,"evictions":0}"#,
    ),
    (
        "fielddata",
        "fielddata",
        r#"{"memory_size_in_bytes":0,"evictions":0}"#,
    ),
    ("completion", "completion", r#"{"size_in_bytes":0}"#),
    (
        "segments",
        "segments",
        r#"{"count":0,"memory_in_bytes":0,"terms_memory_in_bytes":0,"stored_fields_memory_in_bytes":0,"term_vectors_memory_in_bytes":0,"norms_memory_in_bytes":0,"points_memory_in_bytes":0,"doc_values_memory_in_bytes":0,"index_writer_memory_in_bytes":0,"version_map_memory_in_bytes":0,"fixed_bit_set_memory_in_bytes":0}"#,
    ),
    (
        "translog",
        "translog",
        r#"{"operations":0,"size_in_bytes":0,"uncommitted_operations":0,"uncommitted_size_in_bytes":0}"#,
    ),
    (
        "request_cache",
        "request_cache",
        r#"{"memory_size_in_bytes":0,"evictions":0,"hit_count":0,"miss_count":0}"#,
    ),
    (
        "recovery",
        "recovery",
        r#"{"current_as_source":0,"current_as_target":0,"throttle_time_in_millis":0}"#,
    ),
];

// The node has no dedicated shard request-cache store or operation status registry.
const REQUEST_CACHE: &str = r#"{"request_cache":{"size_in_bytes":0,"evictions":0,"hit_count":0,"miss_count":0,"item_count":0,"store_name":"none"}}"#;
const STATUS_COUNTERS: &str = r#"{"doc_status":{"success":0,"user_error":0,"system_failure":0},"search_response_status":{"success":0,"user_error":0,"system_failure":0}}"#;
