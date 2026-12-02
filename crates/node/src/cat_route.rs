//! `GET /_cat/indices` and `GET /_list/indices`: the indices a name, a list
//! or a prefix pattern stands for, a table of them.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/ListIndicesHandler.java`.
//! The table, the paging plan and the token are `oss_coordinator::cat`'s;
//! this reads the descriptors. A `_list` of one prefix is a walk, a page at a
//! time; everything else resolves under the pattern cap and is refused past
//! it rather than cut.

use std::collections::HashSet;
use std::sync::Arc;

use oss_coordinator::cat::indices::{self, Paging};
use oss_coordinator::cat::table::{Page, Table, unsupported};
use oss_format::IndexRecord;
use oss_meta::{DescriptorStore, MetaError, Target};
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use crate::route_util::{flag, refuse, refused, send_table};

/// The most names a pattern may match.
const PATTERN_CAP: usize = 1_000;

/// The buffer a descriptor is read through: the most an index record is.
const DESCRIPTOR_BUFFER: usize = 1 << 20;

/// The most shard commits one table reads for its size columns.
const MAX_SIZE_READS: usize = 100;

/// The commits read at once for the size columns.
const SIZE_READERS: usize = 4;

/// The buffer a shard's commit register is read through: a manifest of
/// some ten thousand files; a larger one leaves its row `null`.
const COMMIT_BUFFER: usize = 1 << 20;

/// What the size columns read of one index row.
struct Sized {
    name: String,
    uuid: String,
    bucket: Option<String>,
    shards: u32,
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
];

/// Serves the index tables over the descriptors.
pub struct CatService {
    descriptors: DescriptorStore,
}

fn unavailable(e: &MetaError) -> RestError {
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
        shards: record.number_of_shards,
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
        Self { descriptors }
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
        let unit = indices::byte_unit(req.param("bytes").as_deref())
            .map_err(RestError::illegal_argument)?;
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
                shape(&mut table, columns.as_deref(), sort.as_deref())?;
                self.sizes(req, &mut table, &sized, unit)?;
                table.answer(format.as_deref(), verbose, Some(page))
            }
            other => {
                let mut table = if healthy {
                    self.named(&index, &mut buf, &mut sized)?
                } else {
                    indices::table()
                };
                shape(&mut table, columns.as_deref(), sort.as_deref())?;
                self.sizes(req, &mut table, &sized, unit)?;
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
        // ALLOC: one entry a name or match, bounded by the expression and the cap a pattern.
        let mut order: Vec<(String, bool)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for name in expression.split(',').map(str::trim) {
            if name.is_empty() {
                continue;
            }
            if let Some(prefix) = name.strip_suffix('*')
                && !prefix.contains('*')
            {
                let matched = self
                    .descriptors
                    .names_with_prefix(prefix, PATTERN_CAP)
                    .map_err(|e| unavailable(&e))?;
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
        let mut table = indices::table();
        for (name, from_pattern) in order {
            let found = self
                .descriptors
                .resolve(&name, buf)
                .map_err(|e| unavailable(&e))?;
            match found.target {
                Target::Index(record) => row(&mut table, sized, &record),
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
                            row(&mut table, sized, &record);
                        }
                    }
                }
                // A pattern filters what exists; a name asked for does not.
                Target::Absent if from_pattern => {}
                Target::Absent => {
                    return Err(crate::get_route::index_not_found(&name));
                }
            }
        }
        Ok(table)
    }
}

impl CatService {
    /// Fills the size columns when `table` draws one: each row's live commit
    /// summed over its shards, a GET a shard, `SIZE_READERS` at once. Refused
    /// before any read past `MAX_SIZE_READS` shards; a row any of whose
    /// shards cannot be read is `null`, never a short sum.
    fn sizes(
        &self,
        req: &mut Request<'_>,
        table: &mut Table<9>,
        sized: &[Sized],
        unit: Option<u64>,
    ) -> Result<(), RestError> {
        if !indices::draws_size(table) {
            return Ok(());
        }
        let reads: usize = sized
            .iter()
            .map(|s| usize::try_from(s.shards).unwrap_or(usize::MAX))
            .fold(0, usize::saturating_add);
        if reads > MAX_SIZE_READS {
            // ALLOC: error path; the refusal's words.
            return Err(refuse(
                400,
                "too_many_shards",
                format!(
                    "the size columns read each shard's commit, and these indices have {reads} shards; \
                     at most {MAX_SIZE_READS} are read a request: narrow the pattern or leave the size columns out"
                ),
            ));
        }
        let readers = SIZE_READERS.min(reads.max(1));
        req.body().reserve(COMMIT_BUFFER.saturating_mul(readers))?;
        // ALLOC: one (row, shard) a read, at most MAX_SIZE_READS.
        let work: Vec<(usize, u32)> = sized
            .iter()
            .enumerate()
            .flat_map(|(at, s)| (0..s.shards).map(move |shard| (at, shard)))
            .collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        // ALLOC: one sum a row, at most the rows.
        let totals: Vec<std::sync::Mutex<Option<u64>>> = sized
            .iter()
            .map(|_| std::sync::Mutex::new(Some(0)))
            .collect();
        std::thread::scope(|scope| {
            for _ in 0..readers {
                scope.spawn(|| {
                    // ALLOC: one buffer a reader, COMMIT_BUFFER, reserved above.
                    let mut buf = vec![0u8; COMMIT_BUFFER];
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&(at, shard)) = work.get(i) else {
                            break;
                        };
                        let Some(s) = sized.get(at) else {
                            break;
                        };
                        let bytes = self
                            .descriptors
                            .commit_bytes(&s.name, &s.uuid, s.bucket.as_deref(), shard, &mut buf)
                            .ok()
                            .flatten();
                        if let Some(total) = totals.get(at) {
                            let mut total = total.lock().unwrap_or_else(|p| p.into_inner());
                            *total = total.zip(bytes).map(|(t, b)| t.saturating_add(b));
                        }
                    }
                });
            }
        });
        // ALLOC: one entry a row, at most the rows.
        let by_name: std::collections::HashMap<&str, Option<u64>> = sized
            .iter()
            .zip(totals)
            .map(|(s, t)| {
                (
                    s.name.as_str(),
                    t.into_inner().unwrap_or_else(|p| p.into_inner()),
                )
            })
            .collect();
        for column in indices::SIZE_COLUMNS {
            // The index name is the row's third cell.
            table.fill(column, |row| {
                let bytes = (*by_name.get(row.get(2)?.as_str())?)?;
                Some(indices::size_cell(bytes, unit))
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
    Ok(router)
}
