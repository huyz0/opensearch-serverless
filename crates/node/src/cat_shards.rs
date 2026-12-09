//! `GET /_cat/shards[/{index}]`: a row a live shard of the indices a name,
//! a list or a prefix pattern stands for, and the reads of shards' live
//! commits the cat tables share.
//!
//! Follows `RestShardsAction` (server/src/main/java/org/opensearch/rest/action/cat/RestShardsAction.java)
//! for the columns it can draw ([cat-shards](../../../docs/specs/cat-shards/SPEC.md)).
//! The rows come from the index records alone: every shard is a started
//! primary, as there is no replica and a shard nobody writes is still served.
//! `store` reads each shard's live commit, only when drawn or sorted by, and
//! past [`MAX_SIZE_READS`] shards the request is refused before any read.

use std::collections::HashMap;

use oss_cluster::routing::IndexRouting;
use oss_coordinator::cat::{indices, shards, table::Page};
use oss_rest::{Request, Response, RestError};

use crate::cat_route::{
    COMMIT_BUFFER, CatService, DESCRIPTOR_BUFFER, MAX_SIZE_READS, SIZE_READERS,
};
use crate::route_util::{flag, refuse, send_table};

#[path = "cat_shards/listing.rs"]
mod listing;

pub(crate) use listing::list_routes;

type Row = (String, String, Option<String>, u32);

/// The most rows a table draws, as the largest `_list` page.
const MAX_ROWS: usize = indices::MAX_SIZE;

impl CatService {
    /// `GET /_cat/shards[/{index}]`.
    pub(crate) fn shards(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .map_or_else(|| "*".to_owned(), |i| i.into_owned());
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one entry a row, at most MAX_ROWS.
        let mut rows: Vec<Row> = Vec::new();
        self.each_named(&index, &mut buf, &mut |record| {
            for shard in IndexRouting::live_of(record.number_of_shards, record.unit_layout) {
                if rows.len() >= MAX_ROWS {
                    return Err(refuse(
                        400,
                        "too_many_shards",
                        // ALLOC: error path; the refusal's words.
                        format!(
                            "these indices have more than {MAX_ROWS} shards: name fewer indices"
                        ),
                    ));
                }
                rows.push((
                    // ALLOC: the names a row's commit is read by, as above.
                    record.name.to_string(),
                    record.uuid.to_string(),
                    record.bucket.as_deref().map(str::to_owned),
                    shard,
                ));
            }
            Ok(())
        })?;
        self.send_shards(req, resp, &rows, None)
    }

    fn send_shards(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        rows: &[Row],
        page: Option<Page<'_>>,
    ) -> Result<(), RestError> {
        let columns = req.param("h");
        let sort = req.param("s");
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let bytes = req.param("bytes");
        let mut table = shards::table();
        for (index, _, _, shard) in rows {
            shards::row(&mut table, index, *shard);
        }
        // Shaped with the sort first, so a key that cannot sort is refused
        // before any commit is read; shaped again once the sizes are in.
        table
            .shape(columns.as_deref(), sort.as_deref())
            .map_err(RestError::illegal_argument)?;
        let drawn = table.draws(shards::SIZE_COLUMN);
        let unit = if drawn {
            indices::byte_unit(bytes.as_deref()).map_err(RestError::illegal_argument)?
        } else {
            None
        };
        let counted = table.draws(shards::DOCS_COLUMN) || shards::sorts_by_docs(sort.as_deref());
        if drawn || counted || shards::sorts_by_size(sort.as_deref()) {
            self.shard_sizes(req, &mut table, rows)?;
        }
        table
            .shape(columns.as_deref(), sort.as_deref())
            .map_err(RestError::illegal_argument)?;
        table.fill(shards::SIZE_COLUMN, |row| {
            // Redrawn from its own cell, still in bytes.
            let bytes = row.get(shards::SIZE_AT)?.parse::<u64>().ok()?;
            Some(indices::size_cell(bytes, unit))
        });
        send_table(resp, &table.answer(format.as_deref(), verbose, page))
    }

    /// Fills `store` with each row's live commit size, refused past
    /// [`MAX_SIZE_READS`] rows before any read.
    fn shard_sizes(
        &self,
        req: &mut Request<'_>,
        table: &mut oss_coordinator::cat::table::Table<6>,
        rows: &[Row],
    ) -> Result<(), RestError> {
        if rows.len() > MAX_SIZE_READS {
            return Err(refuse(
                400,
                "too_many_shards",
                // ALLOC: error path; the refusal's words.
                format!(
                    "store reads each shard's commit, and these indices have {} shards; at most \
                     {MAX_SIZE_READS} are read a request: name fewer indices, or leave store out",
                    rows.len()
                ),
            ));
        }
        // ALLOC: one commit a row, at most MAX_SIZE_READS.
        let commits: Vec<Commit<'_>> = rows
            .iter()
            .map(|(index, uuid, bucket, shard)| Commit {
                index,
                uuid,
                bucket: bucket.as_deref(),
                shard: *shard,
            })
            .collect();
        // One read of each commit gives its size and its document count.
        let read = self.read_each(req, &commits, |c, buf| {
            self.descriptors
                .commit_counts(c.index, c.uuid, c.bucket, c.shard, buf)
                .ok()
                .flatten()
        })?;
        // ALLOC: one entry a row, as above.
        let by_shard: HashMap<(&str, String), _> = rows
            .iter()
            .zip(read)
            // ALLOC: the shard number's text, a key a row.
            .map(|((index, _, _, shard), bytes)| ((index.as_str(), shard.to_string()), bytes))
            .collect();
        table.fill(shards::SIZE_COLUMN, |row| {
            let key = (row.first()?.as_str(), row.get(1)?.clone());
            // ALLOC: one cell a row, in bytes until drawn.
            by_shard.get(&key)?.as_ref()?.bytes.map(|b| b.to_string())
        });
        // A manifest that records no count leaves the cell `null`.
        table.fill(shards::DOCS_COLUMN, |row| {
            let key = (row.first()?.as_str(), row.get(1)?.clone());
            // ALLOC: one cell a row.
            by_shard.get(&key)?.as_ref()?.docs.map(|d| d.to_string())
        });
        Ok(())
    }
}

impl CatService {
    /// What `read` makes of each `commits` entry's live commit, in order,
    /// `SIZE_READERS` at once, each through its reader's buffer. The caller
    /// bounds the reads; the buffers are reserved here.
    pub(crate) fn read_each<T: Send>(
        &self,
        req: &mut Request<'_>,
        commits: &[Commit<'_>],
        read: impl Fn(&Commit<'_>, &mut [u8]) -> Option<T> + Sync,
    ) -> Result<Vec<Option<T>>, RestError> {
        let readers = SIZE_READERS.min(commits.len());
        if readers > 0 {
            req.body().reserve(COMMIT_BUFFER.saturating_mul(readers))?;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        // ALLOC: one slot a read, bounded by the caller.
        let slots: Vec<std::sync::Mutex<Option<T>>> = commits
            .iter()
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        std::thread::scope(|scope| {
            for _ in 0..readers {
                scope.spawn(|| {
                    // ALLOC: one buffer a reader, COMMIT_BUFFER, reserved above.
                    let mut buf = vec![0u8; COMMIT_BUFFER];
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let (Some(c), Some(slot)) = (commits.get(i), slots.get(i)) else {
                            break;
                        };
                        let got = read(c, &mut buf);
                        *slot.lock().unwrap_or_else(|p| p.into_inner()) = got;
                    }
                });
            }
        });
        Ok(slots
            .into_iter()
            .map(|m| m.into_inner().unwrap_or_else(|p| p.into_inner()))
            .collect())
    }
}

/// One shard's live commit to read.
#[derive(Clone, Copy)]
pub(crate) struct Commit<'a> {
    /// The index's name.
    pub(crate) index: &'a str,
    /// The index's uuid.
    pub(crate) uuid: &'a str,
    /// The bucket a bucketed member's commit is in.
    pub(crate) bucket: Option<&'a str>,
    /// The shard, or a live unit's id.
    pub(crate) shard: u32,
}
