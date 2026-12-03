//! `GET /_stats[/{metric}]` and `GET /{index}/_stats[/{metric}]`, in the
//! shape of `IndicesStatsResponse`
//! (server/src/main/java/org/opensearch/action/admin/indices/stats/) at
//! 3.10.0 ([index-stats](../../../docs/specs/index-stats/SPEC.md)).
//!
//! `docs` and `store` are read from each live shard's commit manifest, a
//! register GET a shard, only when the metric path names them, and past
//! [`MAX_SIZE_READS`] shards the request is refused before any read. Every
//! other metric is drawn as zeros of stock's types, as `_nodes/stats` draws
//! them: a node's own counters would change with whichever node answered.

use std::io::Write;
use std::sync::Arc;

use oss_cluster::routing::IndexRouting;
use oss_meta::CommitSegments;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER, MAX_SIZE_READS};
use crate::cat_shards::Commit;
use crate::route_util::refuse;

/// Stock's metrics by their REST name, the key each is drawn under, and its
/// zeros with every key 3.10.0 always writes, in `CommonStats`' order.
const METRICS: [(&str, &str, &str); 16] = [
    ("docs", "docs", ""),
    ("store", "store", ""),
    (
        "indexing",
        "indexing",
        "{\"index_total\":0,\"index_time_in_millis\":0,\"index_current\":0,\"index_failed\":0,\
         \"delete_total\":0,\"delete_time_in_millis\":0,\"delete_current\":0,\"noop_update_total\":0,\
         \"is_throttled\":false,\"throttle_time_in_millis\":0}",
    ),
    (
        "get",
        "get",
        "{\"total\":0,\"time_in_millis\":0,\"exists_total\":0,\"exists_time_in_millis\":0,\
         \"missing_total\":0,\"missing_time_in_millis\":0,\"current\":0}",
    ),
    (
        "search",
        "search",
        "{\"open_contexts\":0,\"query_total\":0,\"query_time_in_millis\":0,\"query_current\":0,\
         \"query_failed\":0,\"concurrent_query_total\":0,\"concurrent_query_time_in_millis\":0,\
         \"concurrent_query_current\":0,\"concurrent_avg_slice_count\":0.0,\"startree_query_total\":0,\
         \"startree_query_time_in_millis\":0,\"startree_query_current\":0,\"startree_query_failed\":0,\
         \"fetch_total\":0,\"fetch_time_in_millis\":0,\"fetch_current\":0,\"scroll_total\":0,\
         \"scroll_time_in_millis\":0,\"scroll_current\":0,\"point_in_time_total\":0,\
         \"point_in_time_time_in_millis\":0,\"point_in_time_current\":0,\"suggest_total\":0,\
         \"suggest_time_in_millis\":0,\"suggest_current\":0,\"search_idle_reactivate_count_total\":0}",
    ),
    (
        "merge",
        "merges",
        "{\"current\":0,\"current_docs\":0,\"current_size_in_bytes\":0,\"total\":0,\
         \"total_time_in_millis\":0,\"total_docs\":0,\"total_size_in_bytes\":0,\
         \"total_stopped_time_in_millis\":0,\"total_throttled_time_in_millis\":0,\
         \"total_auto_throttle_in_bytes\":0,\"unreferenced_file_cleanups_performed\":0}",
    ),
    (
        "refresh",
        "refresh",
        "{\"total\":0,\"total_time_in_millis\":0,\"external_total\":0,\
         \"external_total_time_in_millis\":0,\"listeners\":0}",
    ),
    (
        "flush",
        "flush",
        "{\"total\":0,\"periodic\":0,\"total_time_in_millis\":0}",
    ),
    (
        "warmer",
        "warmer",
        "{\"current\":0,\"total\":0,\"total_time_in_millis\":0}",
    ),
    (
        "query_cache",
        "query_cache",
        "{\"memory_size_in_bytes\":0,\"total_count\":0,\"hit_count\":0,\"miss_count\":0,\
         \"cache_size\":0,\"cache_count\":0,\"evictions\":0}",
    ),
    (
        "fielddata",
        "fielddata",
        "{\"memory_size_in_bytes\":0,\"evictions\":0}",
    ),
    ("completion", "completion", "{\"size_in_bytes\":0}"),
    (
        "segments",
        "segments",
        "{\"count\":0,\"memory_in_bytes\":0,\"terms_memory_in_bytes\":0,\
         \"stored_fields_memory_in_bytes\":0,\"term_vectors_memory_in_bytes\":0,\
         \"norms_memory_in_bytes\":0,\"points_memory_in_bytes\":0,\"doc_values_memory_in_bytes\":0,\
         \"index_writer_memory_in_bytes\":0,\"version_map_memory_in_bytes\":0,\
         \"fixed_bit_set_memory_in_bytes\":0,\"max_unsafe_auto_id_timestamp\":-9223372036854775808,\
         \"file_sizes\":{}}",
    ),
    (
        "translog",
        "translog",
        "{\"operations\":0,\"size_in_bytes\":0,\"uncommitted_operations\":0,\
         \"uncommitted_size_in_bytes\":0,\"earliest_last_modified_age\":0}",
    ),
    (
        "request_cache",
        "request_cache",
        "{\"memory_size_in_bytes\":0,\"evictions\":0,\"hit_count\":0,\"miss_count\":0}",
    ),
    (
        "recovery",
        "recovery",
        "{\"current_as_source\":0,\"current_as_target\":0,\"throttle_time_in_millis\":0}",
    ),
];

/// Where `docs` and `store` are in [`METRICS`].
const DOCS: usize = 0;
const STORE: usize = 1;

/// The bytes an index's answer may take: its name, uuid and two sections of
/// every metric.
const INDEX_ANSWER: usize = 8 << 10;

/// What a stats request takes: `level`, and the hints stock takes that
/// change nothing here.
const PARAMS: &[&str] = &[
    "level",
    "groups",
    "fields",
    "completion_fields",
    "fielddata_fields",
    "include_segment_file_sizes",
    "include_unloaded_segments",
    "forbid_closed_indices",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
    "timeout",
];

/// One named index: its names, its live shards, and what its commits read.
struct Named {
    name: String,
    uuid: String,
    bucket: Option<String>,
    shards: Vec<u32>,
    /// The live documents summed; none when one shard's are not known.
    docs: Option<u64>,
    /// The commit bytes summed; none when one shard's are not known.
    bytes: Option<u64>,
}

impl CatService {
    /// `GET [/{index}]/_stats[/{metric}]`.
    fn index_stats(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let path = req.raw_path().to_owned();
        let wanted = metrics_of(&path, req.path_param("metric").as_deref())?;
        let indices_level = level(req.param("level").as_deref())?;
        let index = req
            .path_param("index")
            .filter(|i| i != "_all")
            .map_or_else(|| "*".to_owned(), |i| i.into_owned());
        let reads = wanted[DOCS] || wanted[STORE];
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one entry an index, bounded by the names and the pattern cap.
        let mut named: Vec<Named> = Vec::new();
        let mut shards = 0usize;
        self.each_named(&index, &mut buf, &mut |record| {
            let live = IndexRouting::live_of(record.number_of_shards, record.unit_layout);
            shards = shards.saturating_add(live.len());
            named.push(Named {
                // ALLOC: the names a commit is read by, one an index.
                name: record.name.to_string(),
                uuid: record.uuid.to_string(),
                bucket: record.bucket.as_deref().map(str::to_owned),
                // Kept only when read: at most MAX_SIZE_READS, refused below.
                shards: if reads && shards <= MAX_SIZE_READS {
                    live
                } else {
                    Vec::new()
                },
                docs: Some(0),
                bytes: Some(0),
            });
            Ok(())
        })?;
        drop(buf);
        let failed = if reads {
            self.read_named(req, &mut named, shards)?
        } else {
            0
        };
        req.body()
            .reserve(INDEX_ANSWER.saturating_mul(named.len().saturating_add(1)))?;
        // ALLOC: the answer, INDEX_ANSWER an index, reserved above.
        let mut out = Vec::with_capacity(INDEX_ANSWER);
        write!(
            out,
            "{{\"_shards\":{{\"total\":{shards},\"successful\":{},\"failed\":{failed}}},\"_all\":{{",
            shards.saturating_sub(failed)
        )?;
        let all = named.iter().fold((Some(0u64), Some(0u64)), |(d, b), n| {
            (
                d.zip(n.docs).map(|(x, y)| x.saturating_add(y)),
                b.zip(n.bytes).map(|(x, y)| x.saturating_add(y)),
            )
        });
        write_both(&mut out, &wanted, all)?;
        out.push(b'}');
        if indices_level {
            out.write_all(b",\"indices\":{")?;
            for (i, n) in named.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_json_str(&mut out, &n.name)?;
                out.write_all(b":{\"uuid\":")?;
                write_json_str(&mut out, &n.uuid)?;
                out.push(b',');
                write_both(&mut out, &wanted, (n.docs, n.bytes))?;
                out.push(b'}');
            }
            out.push(b'}');
        }
        out.push(b'}');
        resp.send(200, JSON, &out)
    }

    /// Reads every live shard's commit of `named` into its sums, refused past
    /// [`MAX_SIZE_READS`] shards before any read; the reads that failed.
    fn read_named(
        &self,
        req: &mut Request<'_>,
        named: &mut [Named],
        shards: usize,
    ) -> Result<usize, RestError> {
        if shards > MAX_SIZE_READS {
            return Err(refuse(
                400,
                "too_many_shards",
                // ALLOC: error path; the refusal's words.
                format!(
                    "docs and store read each shard's commit, and these indices have {shards} \
                     shards; at most {MAX_SIZE_READS} are read a request: name fewer indices, or \
                     leave docs and store out"
                ),
            ));
        }
        // ALLOC: one commit a shard, at most MAX_SIZE_READS.
        let commits: Vec<(usize, Commit<'_>)> = named
            .iter()
            .enumerate()
            .flat_map(|(at, n)| {
                n.shards.iter().map(move |&shard| {
                    let commit = Commit {
                        index: &n.name,
                        uuid: &n.uuid,
                        bucket: n.bucket.as_deref(),
                        shard,
                    };
                    (at, commit)
                })
            })
            .collect();
        // ALLOC: the same commits alone, at most MAX_SIZE_READS.
        let only: Vec<Commit<'_>> = commits.iter().map(|(_, c)| *c).collect();
        let read = self.read_each(req, &only, |c, buf| {
            self.descriptors
                .commit_segments(c.index, c.uuid, c.bucket, c.shard, buf)
                .ok()
        })?;
        // ALLOC: one sum an index.
        let mut sums: Vec<(Option<u64>, Option<u64>)> = vec![(Some(0), Some(0)); named.len()];
        let mut failed = 0usize;
        for ((at, _), got) in commits.iter().zip(read) {
            let (docs, bytes) = match got {
                None => {
                    failed = failed.saturating_add(1);
                    (None, None)
                }
                Some(None) => (Some(0), Some(0)),
                Some(Some(CommitSegments { docs, bytes, .. })) => (docs, bytes),
            };
            if let Some(sum) = sums.get_mut(*at) {
                sum.0 = sum.0.zip(docs).map(|(x, y)| x.saturating_add(y));
                sum.1 = sum.1.zip(bytes).map(|(x, y)| x.saturating_add(y));
            }
        }
        for (n, (docs, bytes)) in named.iter_mut().zip(sums) {
            n.docs = docs;
            n.bytes = bytes;
        }
        Ok(failed)
    }
}

/// Writes `"primaries":{..},"total":{..}`, equal as there is no replica.
fn write_both(
    out: &mut Vec<u8>,
    wanted: &[bool; 16],
    sums: (Option<u64>, Option<u64>),
) -> Result<(), RestError> {
    out.write_all(b"\"primaries\":")?;
    write_section(out, wanted, sums)?;
    out.write_all(b",\"total\":")?;
    write_section(out, wanted, sums)?;
    Ok(())
}

/// Writes one section of the `wanted` metrics; `docs` and `store` only when
/// their sum is known, never a short one.
fn write_section(
    out: &mut Vec<u8>,
    wanted: &[bool; 16],
    (docs, bytes): (Option<u64>, Option<u64>),
) -> Result<(), RestError> {
    out.push(b'{');
    let mut first = true;
    let mut comma = |out: &mut Vec<u8>| {
        if !std::mem::take(&mut first) {
            out.push(b',');
        }
    };
    for (i, (_, key, zeros)) in METRICS.iter().enumerate() {
        if !wanted.get(i).copied().unwrap_or(false) {
            continue;
        }
        match i {
            DOCS => {
                if let Some(d) = docs {
                    comma(out);
                    write!(out, "\"docs\":{{\"count\":{d},\"deleted\":0}}")?;
                }
            }
            STORE => {
                if let Some(b) = bytes {
                    comma(out);
                    write!(
                        out,
                        "\"store\":{{\"size_in_bytes\":{b},\"reserved_in_bytes\":0}}"
                    )?;
                }
            }
            _ => {
                comma(out);
                write!(out, "\"{key}\":{zeros}")?;
            }
        }
    }
    out.push(b'}');
    Ok(())
}

/// The metrics a request draws: every one but `docs` and `store` when none
/// is named, as those read every shard.
///
/// # Errors
///
/// An unknown metric, or `_all` beside another: 400, as stock refuses them.
fn metrics_of(path: &str, metrics: Option<&str>) -> Result<[bool; 16], RestError> {
    let names: Vec<&str> = metrics
        .unwrap_or("_all")
        .split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .collect();
    if names.is_empty() || names == ["_all"] {
        let mut all = [true; 16];
        all[DOCS] = false;
        all[STORE] = false;
        return Ok(all);
    }
    if names.contains(&"_all") {
        return Err(refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: error path; the refusal's words.
            format!(
                "request [{path}] contains _all and individual metrics [{}]",
                metrics.unwrap_or_default()
            ),
        ));
    }
    // ALLOC: error path only; the unknown names, sorted as stock sorts them.
    let mut bad: Vec<&str> = names
        .iter()
        .copied()
        .filter(|m| !METRICS.iter().any(|(rest, _, _)| rest == m))
        .collect();
    if !bad.is_empty() {
        bad.sort_unstable();
        bad.dedup();
        let plural = if bad.len() > 1 { "s" } else { "" };
        return Err(refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: error path; the refusal's words.
            format!(
                "request [{path}] contains unrecognized metric{plural}: [{}]",
                bad.join(", ")
            ),
        ));
    }
    let mut wanted = [false; 16];
    for (i, (rest, _, _)) in METRICS.iter().enumerate() {
        wanted[i] = names.contains(rest);
    }
    Ok(wanted)
}

/// Whether `level` draws `indices`: `indices` (the default) and `shards` do,
/// `cluster` does not.
///
/// # Errors
///
/// Any other level: 400, as stock refuses it.
fn level(level: Option<&str>) -> Result<bool, RestError> {
    let level = level.unwrap_or("indices");
    if level.eq_ignore_ascii_case("cluster") {
        return Ok(false);
    }
    if level.eq_ignore_ascii_case("indices") || level.eq_ignore_ascii_case("shards") {
        return Ok(true);
    }
    Err(refuse(
        400,
        "illegal_argument_exception",
        // ALLOC: error path; the refusal's words.
        format!(
            "level parameter must be one of [cluster] or [indices] or [shards] but was [{level}]"
        ),
    ))
}

/// Registers the four stats paths, and the [`crate::index_recovery`] ones.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn routes(router: Router, service: &Arc<CatService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/_stats",
        "/_stats/{metric}",
        "/{index}/_stats",
        "/{index}/_stats/{metric}",
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.index_stats(req, resp),
        )?;
    }
    crate::index_recovery::routes(router, service)
}
