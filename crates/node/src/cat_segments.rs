//! `GET /_cat/segments[/{index}]`: a row a segment of each live shard's
//! commit, read from the shard's commit manifest, a register GET a shard.
//!
//! Follows `RestSegmentsAction` (server/src/main/java/org/opensearch/rest/action/cat/RestSegmentsAction.java)
//! at 3.10.0 for the columns a manifest gives
//! ([cat-segments](../../../docs/specs/cat-segments/SPEC.md)). A segment's
//! document counts and version are in its own files, so they are drawn only
//! when named, and then from what the manifest records.

use oss_cluster::routing::IndexRouting;
use oss_coordinator::cat::indices;
use oss_coordinator::cat::table::Table;
use oss_meta::CommitSegments;
use oss_rest::{Request, Response, RestError};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER, MAX_SIZE_READS};
use crate::cat_shards::Commit;
use crate::route_util::{flag, refuse, send_table};

/// The columns, as `RestSegmentsAction#getTableWithHeader` names them.
const COLUMNS: [&str; 15] = [
    "index",
    "shard",
    "prirep",
    "ip",
    "id",
    "segment",
    "generation",
    "docs.count",
    "docs.deleted",
    "size",
    "size.memory",
    "committed",
    "searchable",
    "version",
    "compound",
];

/// The columns drawn when `h` names none: stock's, less the three a
/// segment's own files hold and `ip`, as no node holds a shard.
const DEFAULTS: &[&str] = &[
    "index",
    "shard",
    "prirep",
    "segment",
    "generation",
    "size",
    "size.memory",
    "committed",
    "searchable",
    "compound",
];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("i", "index"),
    ("idx", "index"),
    ("s", "shard"),
    ("sh", "shard"),
    ("p", "prirep"),
    ("pr", "prirep"),
    ("primaryOrReplica", "prirep"),
    ("seg", "segment"),
    ("g", "generation"),
    ("gen", "generation"),
    ("dc", "docs.count"),
    ("docsCount", "docs.count"),
    ("dd", "docs.deleted"),
    ("docsDeleted", "docs.deleted"),
    ("si", "size"),
    ("sm", "size.memory"),
    ("sizeMemory", "size.memory"),
    ("ic", "committed"),
    ("isCommitted", "committed"),
    ("is", "searchable"),
    ("isSearchable", "searchable"),
    ("v", "version"),
    ("ver", "version"),
    ("ico", "compound"),
    ("isCompound", "compound"),
];

/// The most rows a table draws, as `_cat/shards`'s.
const MAX_ROWS: usize = indices::MAX_SIZE;

/// Where `size` is in a row, in bytes until drawn.
const SIZE_AT: usize = 9;

impl CatService {
    /// `GET /_cat/segments[/{index}]`.
    pub(crate) fn segments(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .map_or_else(|| "*".to_owned(), |i| i.into_owned());
        let columns = req.param("h");
        let sort = req.param("s");
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let bytes = req.param("bytes");
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one entry a live shard, refused past MAX_SIZE_READS.
        let mut shards: Vec<(String, String, Option<String>, u32)> = Vec::new();
        self.each_named(&index, &mut buf, &mut |record| {
            for shard in IndexRouting::live_of(record.number_of_shards, record.unit_layout) {
                if shards.len() >= MAX_SIZE_READS {
                    return Err(refuse(
                        400,
                        "too_many_shards",
                        // ALLOC: error path; the refusal's words.
                        format!(
                            "_cat/segments reads each shard's commit, and at most \
                             {MAX_SIZE_READS} are read a request: name fewer indices"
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
        let mut table = Table::new(COLUMNS)
            .with_defaults(DEFAULTS)
            .with_aliases(ALIASES);
        // A key that cannot sort is refused before any commit is read.
        table
            .shape(columns.as_deref(), sort.as_deref())
            .map_err(RestError::illegal_argument)?;
        let unit = if table.draws("size") {
            indices::byte_unit(bytes.as_deref()).map_err(RestError::illegal_argument)?
        } else {
            None
        };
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
                .flatten()
        })?;
        let rows = read
            .iter()
            .flatten()
            .fold(0usize, |n, c| n.saturating_add(c.segments.len()));
        if rows > MAX_ROWS {
            return Err(refuse(
                400,
                "too_many_segments",
                // ALLOC: error path; the refusal's words.
                format!(
                    "these shards hold {rows} segments, and at most {MAX_ROWS} are drawn a \
                     request: name fewer indices"
                ),
            ));
        }
        for ((index, _, _, shard), commit) in shards.iter().zip(read) {
            let Some(CommitSegments { segments, docs, .. }) = commit else {
                continue;
            };
            let one = segments.len() == 1;
            for segment in segments {
                // ALLOC: fifteen short cells a segment, at most MAX_ROWS segments.
                table.row_opt([
                    Some(index.clone()),
                    Some(shard.to_string()),
                    Some("p".to_owned()),
                    Some(String::new()),
                    Some(String::new()),
                    Some(segment.name),
                    Some(segment.generation.to_string()),
                    docs.filter(|_| one).map(|d| d.to_string()),
                    None,
                    segment.bytes.map(|b| b.to_string()),
                    Some("0".to_owned()),
                    Some("true".to_owned()),
                    Some("true".to_owned()),
                    None,
                    Some(segment.compound.to_string()),
                ]);
            }
        }
        table
            .shape(columns.as_deref(), sort.as_deref())
            .map_err(RestError::illegal_argument)?;
        table.fill("size", |row| {
            // Redrawn from its own cell, still in bytes.
            let bytes = row.get(SIZE_AT)?.parse::<u64>().ok()?;
            Some(indices::size_cell(bytes, unit))
        });
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }
}
