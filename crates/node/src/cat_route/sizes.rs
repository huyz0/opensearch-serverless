//! The size and document columns of `_cat/indices`: one read of each shard's
//! live commit fills both ([cat-store-size](../../../../docs/specs/cat-store-size/SPEC.md),
//! [cat-docs-count](../../../../docs/specs/cat-docs-count/SPEC.md)).

use oss_coordinator::cat::indices;
use oss_coordinator::cat::table::Table;
use oss_rest::{Request, RestError};

use super::{CatService, MAX_SIZE_READS, Pair, Sized, shape};
use crate::cat_shards::Commit;
use crate::route_util::refuse;

impl CatService {
    /// Fills the size columns when `table` draws one: each row's live commit
    /// summed over its shards, a GET a shard, `SIZE_READERS` at once. Refused
    /// before any read past `MAX_SIZE_READS` shards; a row any of whose
    /// shards cannot be read is `null`, never a short sum.
    /// Applies `h` and `s` to `table`, filling the size columns between
    /// the two when one is drawn or sorted by: in bytes first, so a sort by
    /// size orders numbers, then in the `bytes` unit, which is checked only
    /// when a size is drawn.
    pub(crate) fn shape_sized(
        &self,
        req: &mut Request<'_>,
        table: &mut Table<13>,
        sized: &[Sized],
        (columns, sort): (Option<&str>, Option<&str>),
        bytes: Option<&str>,
    ) -> Result<(), RestError> {
        shape(table, columns, None)?;
        let drawn = indices::draws_size(table);
        let unit = if drawn {
            indices::byte_unit(bytes).map_err(RestError::illegal_argument)?
        } else {
            None
        };
        let sizes = drawn || indices::sorts_by_size(sort);
        let docs = indices::draws_docs(table) || indices::sorts_by_docs(sort);
        if sizes || docs {
            self.sizes(req, table, sized, docs)?;
        }
        shape(table, columns, sort)?;
        for (at, column) in indices::SIZE_COLUMNS.iter().enumerate() {
            table.fill(column, |row| {
                // Each column redrawn from its own cell, still in bytes.
                let bytes = row
                    .get(indices::SIZE_AT.saturating_add(at))?
                    .parse::<u64>()
                    .ok()?;
                Some(indices::size_cell(bytes, unit))
            });
        }
        Ok(())
    }

    fn sizes(
        &self,
        req: &mut Request<'_>,
        table: &mut Table<13>,
        sized: &[Sized],
        docs: bool,
    ) -> Result<(), RestError> {
        let reads: usize = sized
            .iter()
            .map(|s| s.shards.as_ref().map_or(0, Vec::len))
            .fold(0, usize::saturating_add);
        if reads > MAX_SIZE_READS {
            // ALLOC: error path; the refusal's words.
            return Err(refuse(
                400,
                "too_many_shards",
                format!(
                    "the size and document columns read each shard's commit, and these indices have {reads} shards; \
                     at most {MAX_SIZE_READS} are read a request: name fewer indices, ask for a smaller page, or leave those columns out"
                ),
            ));
        }
        // ALLOC: one (row, shard) a read, at most MAX_SIZE_READS.
        let work: Vec<(usize, Commit<'_>)> = sized
            .iter()
            .enumerate()
            .flat_map(|(at, s)| {
                s.shards.iter().flatten().map(move |shard| {
                    (
                        at,
                        Commit {
                            index: &s.name,
                            uuid: &s.uuid,
                            bucket: s.bucket.as_deref(),
                            shard: *shard,
                        },
                    )
                })
            })
            .collect();
        // ALLOC: one commit a read, as above.
        let commits: Vec<Commit<'_>> = work.iter().map(|(_, c)| *c).collect();
        // Bytes alone read the manifest's lengths; a document count rides on
        // the same read.
        let read: Vec<Option<Pair>> = self
            .read_each(req, &commits, |c, buf| {
                self.descriptors
                    .commit_counts(c.index, c.uuid, c.bucket, c.shard, buf)
                    .ok()
                    .flatten()
            })?
            .into_iter()
            .map(|got| got.map(|c| (c.bytes, c.docs)))
            .collect();
        // ALLOC: one sum a row, at most the rows. The count is unknown
        // (`None`) once any shard's manifest records none, never a short sum.
        let mut totals: Vec<Option<Pair>> = sized
            .iter()
            .map(|s| s.shards.as_ref().map(|_| (Some(0), Some(0))))
            .collect();
        for ((at, _), got) in work.iter().zip(read) {
            let Some(total) = totals.get_mut(*at) else {
                continue;
            };
            *total = match (*total, got) {
                (Some((b, d)), Some((more_b, more_d))) => Some((
                    b.zip(more_b).map(|(x, y)| x.saturating_add(y)),
                    d.zip(more_d).map(|(x, y)| x.saturating_add(y)),
                )),
                _ => None,
            };
        }
        // ALLOC: one entry a row, at most the rows.
        let by_name: std::collections::HashMap<&str, Option<Pair>> = sized
            .iter()
            .zip(totals)
            .map(|(s, t)| (s.name.as_str(), t))
            .collect();
        for column in indices::SIZE_COLUMNS {
            // The index name is the row's third cell.
            table.fill(column, |row| {
                let (bytes, _) = (*by_name.get(row.get(2)?.as_str())?)?;
                let bytes = bytes?;
                // ALLOC: one cell a row, in bytes until drawn.
                Some(bytes.to_string())
            });
        }
        if docs {
            for (at, column) in indices::DOC_COLUMNS.iter().enumerate() {
                table.fill(column, |row| {
                    let (_, count) = (*by_name.get(row.get(2)?.as_str())?)?;
                    // No replicas, and a commit records no deleted count: 0.
                    // ALLOC: one cell a row.
                    Some(
                        if at % 2 == 0 {
                            count?
                        } else {
                            count.map(|_| 0)?
                        }
                        .to_string(),
                    )
                });
            }
        }
        Ok(())
    }
}
