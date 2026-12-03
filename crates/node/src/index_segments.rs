//! `GET [/{index}]/_segments`, in the shape of `IndicesSegmentResponse`
//! (server/src/main/java/org/opensearch/action/admin/indices/segments/) at
//! 3.10.0 ([index-segments](../../../docs/specs/index-segments/SPEC.md)).
//!
//! Each live shard's segments come from its commit manifest, a register GET a
//! shard, as `_cat/segments` reads them; past [`MAX_SIZE_READS`] shards the
//! request is refused before any read. A segment's counts and version are in
//! its own files, so only a one-segment shard's live count is drawn.

use std::io::Write;
use std::sync::Arc;

use oss_cluster::routing::IndexRouting;
use oss_coordinator::cat::indices;
use oss_meta::CommitSegments;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER, MAX_SIZE_READS};
use crate::cat_shards::Commit;
use crate::route_util::{flag, refuse};

/// The most segments an answer draws, as `_cat/segments`'s rows.
const MAX_SEGMENTS: usize = indices::MAX_SIZE;

/// The bytes a segment's entry may take, and a shard's or an index's frame.
const ENTRY: usize = 256;

/// What the route takes: `ignore_unavailable`, and the hints stock reads
/// that change nothing here.
const PARAMS: &[&str] = &[
    "verbose",
    "expand_wildcards",
    "ignore_unavailable",
    "allow_no_indices",
];

impl CatService {
    /// `GET [/{index}]/_segments`.
    fn index_segments(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .filter(|i| i != "_all")
            .map_or_else(|| "*".to_owned(), |i| i.into_owned());
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one entry a live shard, refused past MAX_SIZE_READS.
        let mut shards: Vec<(String, String, Option<String>, u32)> = Vec::new();
        let missing_ok = flag(req, "ignore_unavailable", false);
        self.each_found(&index, &mut buf, missing_ok, &mut |record| {
            for shard in IndexRouting::live_of(record.number_of_shards, record.unit_layout) {
                if shards.len() >= MAX_SIZE_READS {
                    return Err(refuse(
                        400,
                        "too_many_shards",
                        // ALLOC: error path; the refusal's words.
                        format!(
                            "_segments reads each shard's commit, and at most {MAX_SIZE_READS} \
                             are read a request: name fewer indices"
                        ),
                    ));
                }
                shards.push((
                    // ALLOC: the names a shard's commit is read by.
                    record.name.to_string(),
                    record.uuid.to_string(),
                    record.bucket.as_deref().map(str::to_owned),
                    shard,
                ));
            }
            Ok(())
        })?;
        drop(buf);
        // ALLOC: one commit a shard, at most MAX_SIZE_READS.
        let commits: Vec<Commit<'_>> = shards
            .iter()
            .map(|(index, uuid, bucket, shard)| Commit {
                index,
                uuid,
                bucket: bucket.as_deref(),
                shard: *shard,
            })
            .collect();
        let read = self.read_each(req, &commits, |c, buf| {
            self.descriptors
                .commit_segments(c.index, c.uuid, c.bucket, c.shard, buf)
                .ok()
        })?;
        let segments = read
            .iter()
            .flatten()
            .flatten()
            .fold(0usize, |n, c| n.saturating_add(c.segments.len()));
        if segments > MAX_SEGMENTS {
            return Err(refuse(
                400,
                "too_many_segments",
                // ALLOC: error path; the refusal's words.
                format!(
                    "these shards hold {segments} segments, and at most {MAX_SEGMENTS} are drawn \
                     a request: name fewer indices"
                ),
            ));
        }
        let failed = read.iter().filter(|r| r.is_none()).count();
        let frames = shards.len().saturating_add(1);
        let size = ENTRY.saturating_mul(segments.saturating_add(frames));
        req.body().reserve(size)?;
        // ALLOC: the answer, ENTRY a segment, shard and index, reserved above.
        let mut out = Vec::with_capacity(size);
        write!(
            out,
            "{{\"_shards\":{{\"total\":{},\"successful\":{},\"failed\":{failed}}},\"indices\":{{",
            shards.len(),
            shards.len().saturating_sub(failed)
        )?;
        // An index is drawn from its first shard with segments, as stock
        // leaves out one with none.
        let mut open: Option<&str> = None;
        for ((name, _, _, shard), got) in shards.iter().zip(&read) {
            let Some(Some(commit)) = got else {
                continue;
            };
            if open == Some(name.as_str()) {
                out.push(b',');
            } else {
                if open.is_some() {
                    out.write_all(b"}},")?;
                }
                write_json_str(&mut out, name)?;
                out.write_all(b":{\"shards\":{")?;
                open = Some(name.as_str());
            }
            write_shard(&mut out, *shard, commit)?;
        }
        if open.is_some() {
            out.write_all(b"}}")?;
        }
        out.write_all(b"}}")?;
        resp.send(200, JSON, &out)
    }
}

/// Writes `"<shard>":[{routing, counts, segments}]`, its one started primary.
fn write_shard(out: &mut Vec<u8>, shard: u32, commit: &CommitSegments) -> Result<(), RestError> {
    let n = commit.segments.len();
    write!(
        out,
        "\"{shard}\":[{{\"routing\":{{\"state\":\"STARTED\",\"primary\":true,\"node\":null}},\
         \"num_committed_segments\":{n},\"num_search_segments\":{n},\"segments\":{{"
    )?;
    let docs = commit.docs.filter(|_| n == 1);
    for (i, segment) in commit.segments.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        write_json_str(&mut *out, &segment.name)?;
        write!(out, ":{{\"generation\":{}", segment.generation)?;
        if let Some(d) = docs {
            write!(out, ",\"num_docs\":{d}")?;
        }
        if let Some(b) = segment.bytes {
            write!(out, ",\"size_in_bytes\":{b}")?;
        }
        write!(
            out,
            ",\"memory_in_bytes\":0,\"committed\":true,\"search\":true,\"compound\":{}}}",
            segment.compound
        )?;
    }
    out.write_all(b"}}]")?;
    Ok(())
}

/// Registers `GET /_segments` and `GET /{index}/_segments`.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn routes(router: Router, service: &Arc<CatService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_segments", "/{index}/_segments"] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.index_segments(req, resp),
        )?;
    }
    Ok(router)
}
