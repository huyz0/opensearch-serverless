//! `GET /_cat/indices` and `GET /_list/indices`: the indices a name, a list
//! or a prefix pattern stands for, a table of them; `GET /_cat/shards` is
//! registered here and drawn in `cat_shards`.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/ListIndicesHandler.java`.
//! The table, the paging plan and the token are `oss_coordinator::cat`'s;
//! this reads the descriptors. A `_list` of one prefix is a walk, a page at a
//! time; everything else resolves under the pattern cap and is refused past
//! it rather than cut.

use std::collections::HashSet;
use std::sync::Arc;

use oss_cluster::routing::IndexRouting;
use oss_coordinator::cat::indices::{self, Paging};
use oss_coordinator::cat::table::{Page, Table, unsupported};
use oss_format::IndexRecord;
use oss_meta::{DescriptorStore, MetaError, Target};
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use crate::cat_shards::Commit;
use crate::route_util::{flag, refuse, refused, send_table};

/// The most names the patterns of one request may match.
const PATTERN_CAP: usize = 1_000;

/// The buffer a descriptor is read through: the most an index record is.
pub(crate) const DESCRIPTOR_BUFFER: usize = 1 << 20;

/// The most shard commits one table reads for its size columns.
pub(crate) const MAX_SIZE_READS: usize = 100;

/// The commits read at once for the size columns.
pub(crate) const SIZE_READERS: usize = 4;

/// The buffer a shard's commit register is read through: a manifest of
/// some ten thousand files; a larger one leaves its row `null`.
pub(crate) const COMMIT_BUFFER: usize = 1 << 20;

/// What the size columns read of one index row.
struct Sized {
    name: String,
    uuid: String,
    bucket: Option<String>,
    /// The shards a size sums: the live unit ids of an index laid out in
    /// units, `0..number_of_shards` otherwise; none when a layout does not
    /// read, and the row is then `null`.
    shards: Option<Vec<u32>>,
}

/// What a `_cat/indices` request takes: the table's options, and the hints
/// the shell reads and ignores.
const CAT_PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "bytes",
    "time",
    "help",
    "health",
    "pri",
    "expand_wildcards",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
    "sort",
    "size",
    "next_token",
    "include_unloaded_segments",
];

/// What a `_cat/shards` request takes: the table's options, and the hints
/// stock takes that change nothing here.
const SHARDS_PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "bytes",
    "time",
    "help",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
];

/// Serves the index tables over the descriptors.
pub struct CatService {
    pub(crate) descriptors: DescriptorStore,
    pub(crate) list_record_bytes: usize,
}

pub(crate) fn unavailable(e: &MetaError) -> RestError {
    match e {
        MetaError::TooManyMatches { .. } => {
            // ALLOC: error path; the refusal's words.
            refuse(400, "too_many_indices", e.to_string())
        }
        // ALLOC: error path; the failure's words.
        _ => refuse(503, "metadata_unavailable", e.to_string()),
    }
}

/// Applies `h` and `s` to `table`; an unknown sort key is 400.
fn shape(table: &mut Table<9>, columns: Option<&str>, sort: Option<&str>) -> Result<(), RestError> {
    table
        .shape(columns, sort)
        .map_err(RestError::illegal_argument)
}

fn row(table: &mut Table<9>, sized: &mut Vec<Sized>, record: &IndexRecord<'_>) {
    let version = u64::try_from(record.mapping_version).unwrap_or(0);
    // ALLOC: one entry a row, bounded by the rows the table holds.
    sized.push(Sized {
        name: record.name.to_string(),
        uuid: record.uuid.to_string(),
        bucket: record.bucket.as_deref().map(str::to_owned),
        shards: {
            let live = IndexRouting::live_of(record.number_of_shards, record.unit_layout);
            (record.unit_layout.is_none() || !live.is_empty()).then_some(live)
        },
    });
    indices::row(
        table,
        &record.name,
        &record.uuid,
        record.number_of_shards,
        version,
    );
}

impl CatService {
    /// A service over `descriptors`.
    pub fn new(descriptors: DescriptorStore) -> Self {
        Self {
            descriptors,
            list_record_bytes: DESCRIPTOR_BUFFER,
        }
    }

    /// `GET /_cat/indices[/{index}]` and `GET /_list/indices[/{index}]`.
    pub fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        listing: bool,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .map_or_else(|| "*".to_owned(), |i| i.into_owned());
        let columns = req.param("h");
        let sort = req.param("s");
        // A walk sorts by name across pages; `s` would sort within one.
        let refusal = if listing {
            unsupported(None, sort.as_deref())
        } else {
            None
        };
        let healthy = match req.param("health").as_deref() {
            None | Some("green") => true,
            Some("yellow" | "red") => false,
            Some(other) => {
                return Err(RestError::illegal_argument(format!(
                    "unknown cluster health status [{other}]"
                )));
            }
        };
        let size = req.param("size");
        let token = req.param("next_token");
        let paging = indices::plan(listing, &index, size.as_deref(), token.as_deref(), refusal)
            .map_err(refused)?;
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let bytes = req.param("bytes");
        // ALLOC: one entry a row, bounded by the page size or the pattern cap.
        let mut sized: Vec<Sized> = Vec::new();
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer a request, DESCRIPTOR_BUFFER, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        let answer = match paging {
            Some(Paging {
                prefix: Some(prefix),
                after,
                size,
            }) => {
                let mut table = indices::table();
                let next = self
                    .descriptors
                    .list_page(&prefix, after.as_deref(), size, &mut buf, &mut |r| {
                        if healthy {
                            row(&mut table, &mut sized, r);
                        }
                    })
                    .map_err(|e| unavailable(&e))?;
                let token = next.map(|after| indices::token(&prefix, &after));
                let page = Page {
                    entity: "indices",
                    next_token: token.as_deref(),
                };
                self.shape_sized(
                    req,
                    &mut table,
                    &sized,
                    (columns.as_deref(), sort.as_deref()),
                    bytes.as_deref(),
                )?;
                table.answer(format.as_deref(), verbose, Some(page))
            }
            other => {
                let mut table = if healthy {
                    self.named(&index, &mut buf, &mut sized)?
                } else {
                    indices::table()
                };
                self.shape_sized(
                    req,
                    &mut table,
                    &sized,
                    (columns.as_deref(), sort.as_deref()),
                    bytes.as_deref(),
                )?;
                let page = other.map(|_| Page {
                    entity: "indices",
                    next_token: None,
                });
                table.answer(format.as_deref(), verbose, page)
            }
        };
        send_table(resp, &answer)
    }

    /// The table of the indices `expression` (names, a list, prefix
    /// patterns) stands for.
    fn named(
        &self,
        expression: &str,
        buf: &mut [u8],
        sized: &mut Vec<Sized>,
    ) -> Result<Table<9>, RestError> {
        let mut table = indices::table();
        self.each_named(expression, buf, &mut |record| {
            row(&mut table, sized, record);
            Ok(())
        })?;
        Ok(table)
    }

    /// Calls `each` with every index `expression` (names, a list, prefix
    /// patterns) stands for, once each, in the order asked: a pattern's
    /// matches in name order, an alias's members in its order. Refused past
    /// the pattern cap, and for a name asked for that does not exist. The
    /// first error `each` returns ends the reads and is returned.
    pub(crate) fn each_named(
        &self,
        expression: &str,
        buf: &mut [u8],
        each: &mut dyn FnMut(&IndexRecord<'_>) -> Result<(), RestError>,
    ) -> Result<(), RestError> {
        self.each_found(expression, buf, false, each)
    }

    /// [`Self::each_named`], a name asked for that does not exist skipped
    /// when `missing_ok`.
    pub(crate) fn each_found(
        &self,
        expression: &str,
        buf: &mut [u8],
        missing_ok: bool,
        each: &mut dyn FnMut(&IndexRecord<'_>) -> Result<(), RestError>,
    ) -> Result<(), RestError> {
        // ALLOC: one entry a name or match, bounded by the expression and the cap a request.
        let mut order: Vec<(String, bool)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut matches = 0usize;
        for name in expression.split(',').map(str::trim) {
            if name.is_empty() {
                continue;
            }
            if let Some(prefix) = name.strip_suffix('*')
                && !prefix.contains('*')
            {
                // One cap for the request, however many patterns share it.
                let left = PATTERN_CAP.saturating_sub(matches);
                let matched = if left == 0 {
                    Err(MetaError::TooManyMatches {
                        // ALLOC: error path; the prefix for the refusal's words.
                        prefix: prefix.to_owned(),
                        cap: PATTERN_CAP,
                    })
                } else {
                    self.descriptors.names_with_prefix(prefix, left)
                }
                .map_err(|e| unavailable(&e))?;
                matches = matches.saturating_add(matched.len());
                for m in matched {
                    if seen.insert(m.clone()) {
                        order.push((m, true));
                    }
                }
            } else if name.contains(['*', '?']) {
                return Err(RestError::illegal_argument(format!(
                    "only a trailing-wildcard pattern is supported, and [{name}] is not one"
                )));
            } else if seen.insert(name.to_owned()) {
                order.push((name.to_owned(), false));
            }
        }
        for (name, from_pattern) in order {
            let found = self
                .descriptors
                .resolve(&name, buf)
                .map_err(|e| unavailable(&e))?;
            match found.target {
                Target::Index(record) => each(&record)?,
                Target::Alias(alias) => {
                    // ALLOC: the members' names, bounded by the alias record.
                    let members: Vec<String> =
                        alias.indices.iter().map(|m| m.to_string()).collect();
                    for member in members {
                        if !seen.insert(member.clone()) {
                            continue;
                        }
                        if let Some(record) = self
                            .descriptors
                            .get(&member, buf)
                            .map_err(|e| unavailable(&e))?
                        {
                            each(&record)?;
                        }
                    }
                }
                // A pattern filters what exists; a name asked for does not,
                // unless the caller skips it.
                Target::Absent if from_pattern || missing_ok => {}
                Target::Absent => {
                    return Err(crate::get_route::index_not_found(&name));
                }
            }
        }
        Ok(())
    }
}

impl CatService {
    /// Fills the size columns when `table` draws one: each row's live commit
    /// summed over its shards, a GET a shard, `SIZE_READERS` at once. Refused
    /// before any read past `MAX_SIZE_READS` shards; a row any of whose
    /// shards cannot be read is `null`, never a short sum.
    /// Applies `h` and `s` to `table`, filling the size columns between
    /// the two when one is drawn or sorted by: in bytes first, so a sort by
    /// size orders numbers, then in the `bytes` unit, which is checked only
    /// when a size is drawn.
    fn shape_sized(
        &self,
        req: &mut Request<'_>,
        table: &mut Table<9>,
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
        if drawn || indices::sorts_by_size(sort) {
            self.sizes(req, table, sized)?;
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
        table: &mut Table<9>,
        sized: &[Sized],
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
                    "the size columns read each shard's commit, and these indices have {reads} shards; \
                     at most {MAX_SIZE_READS} are read a request: name fewer indices, ask for a smaller page, or leave the size columns out"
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
        let bytes = self.read_commits(req, &commits)?;
        // ALLOC: one sum a row, at most the rows.
        let mut totals: Vec<Option<u64>> =
            sized.iter().map(|s| s.shards.as_ref().map(|_| 0)).collect();
        for ((at, _), read) in work.iter().zip(bytes) {
            if let Some(total) = totals.get_mut(*at) {
                *total = total.zip(read).map(|(t, b)| t.saturating_add(b));
            }
        }
        // ALLOC: one entry a row, at most the rows.
        let by_name: std::collections::HashMap<&str, Option<u64>> = sized
            .iter()
            .zip(totals)
            .map(|(s, t)| (s.name.as_str(), t))
            .collect();
        for column in indices::SIZE_COLUMNS {
            // The index name is the row's third cell.
            table.fill(column, |row| {
                let bytes = (*by_name.get(row.get(2)?.as_str())?)?;
                // ALLOC: one cell a row, in bytes until drawn.
                Some(bytes.to_string())
            });
        }
        Ok(())
    }
}

/// The routes of the index tables.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<CatService>) -> Result<Router, RouteError> {
    let mut router = router;
    let table: [(&'static str, bool); 4] = [
        ("/_cat/indices", false),
        ("/_cat/indices/{index}", false),
        ("/_list/indices", true),
        ("/_list/indices/{index}", true),
    ];
    for (path, listing) in table {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            CAT_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                service.handle(req, resp, listing)
            },
        )?;
    }
    for path in ["/_cat/shards", "/_cat/shards/{index}"] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            SHARDS_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.shards(req, resp),
        )?;
    }
    for path in ["/_cat/segments", "/_cat/segments/{index}"] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            SHARDS_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.segments(req, resp),
        )?;
    }
    let router = crate::cat_shards::list_routes(router, &service)?;
    crate::index_stats::routes(router, &service)
}
