//! The stock List route inventory and paged table of logical primaries.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::Arc;

use oss_cluster::routing::IndexRouting;
use oss_coordinator::cat::shards::{ShardCursor, ShardPage, ShardPageError, shard_token};
use oss_coordinator::cat::table::Page;
use oss_format::IndexRecord;
use oss_rest::{Exception, Method, Request, Response, RestError, RouteError, Router};

use super::{CatService, DESCRIPTOR_BUFFER, Row};
use crate::cat_route::unavailable;
use crate::route_util::refuse;

#[path = "descriptor_reads.rs"]
mod descriptor_reads;
#[path = "params.rs"]
mod params;
#[path = "selection.rs"]
mod selection;

use params::{check_shard_options, help};

use selection::{Admitted, Record, Selection, read_records, too_many_targets};

const ROUTES: &str =
    ":‑|\n/_list/indices\n/_list/indices/{index}\n/_list/shards\n/_list/shards/{index}\n";
const PARAMS: &[&str] = &[
    "index",
    "format",
    "h",
    "s",
    "v",
    "bytes",
    "time",
    "help",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
    "cancel_after_time_interval",
    "size",
    "sort",
    "next_token",
];
const MAX_TARGETS: usize = 1_000;
const RAW_PAGE_KEYS: usize = 256;
const HELP: &str = concat!(
    "index  | i,idx                 | index name\n",
    "shard  | s,sh                  | shard name\n",
    "prirep | p,pr,primaryOrReplica | primary or replica\n",
    "state  | st                    | shard state\n",
    "store  | sto                   | store size of shard (how much disk it uses)\n",
);
const END_OF_INDEX: u32 = i32::MAX.cast_unsigned();

/// Registers the List route inventory and both shard views.
pub(crate) fn list_routes(router: Router, service: &Arc<CatService>) -> Result<Router, RouteError> {
    let mut router = router.route(
        Method::Get,
        "/_list",
        &["format"],
        |_req: &mut Request<'_>, resp: &mut Response<'_>| {
            resp.send(200, "text/plain; charset=UTF-8", ROUTES.as_bytes())
        },
    )?;
    for path in ["/_list/shards", "/_list/shards/{index}"] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.list_shards(req, resp),
        )?;
    }
    Ok(router)
}

fn page_error(error: ShardPageError) -> RestError {
    match error {
        ShardPageError::IllegalArgument(reason) => RestError::illegal_argument(reason),
        ShardPageError::InvalidInteger(raw) => {
            // ALLOC: error path; the parameter and its numeric cause.
            let reason = format!("Failed to parse int parameter [size] with value [{raw}]");
            // ALLOC: error path; the bounded parameter appears once in the cause.
            let cause = Exception::new(
                "number_format_exception",
                format!("For input string: \"{raw}\""),
            );
            RestError::exception(
                400,
                Exception::new("illegal_argument_exception", reason).caused_by(cause),
            )
        }

        ShardPageError::InvalidToken => refuse(
            400,
            "parse_exception",
            "Parameter [next_token] has been tainted and is incorrect. Please provide a valid [next_token].",
        ),
    }
}

fn prefix(expression: &str) -> Option<&str> {
    if expression == "_all" {
        return Some("");
    }
    expression
        .strip_suffix('*')
        .filter(|prefix| !prefix.contains([',', '*', '?']))
}

impl CatService {
    /// Sets the descriptor buffer limit for paged shard inventory from the node configuration.
    #[must_use]
    pub fn with_list_record_bytes(mut self, bytes: usize) -> Self {
        self.list_record_bytes = bytes;
        self
    }

    fn list_shards(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if help(req)? {
            return resp.send(200, "text/plain; charset=UTF-8", HELP.as_bytes());
        }
        let selectors = req.raw_query().len().saturating_add(req.raw_path().len());
        req.body().reserve(selectors.saturating_mul(64))?;
        let expression = req.path_param("index").or_else(|| req.param("index"));
        let expression = expression.as_deref().unwrap_or("*");
        let page = ShardPage::parse(
            req.param("size").as_deref(),
            req.param("sort").as_deref(),
            req.param("next_token").as_deref(),
        )
        .map_err(page_error)?;
        check_shard_options(req)?;
        let prefix = prefix(expression);
        if let Some(cursor) = &page.after {
            let raw_position = cursor.shard == END_OF_INDEX;
            if (raw_position && (prefix.is_none() || cursor.created_at != 0))
                || (!raw_position && oss_meta::validate_index_or_alias(&cursor.index).is_err())
                || prefix.is_some_and(|prefix| !cursor.index.starts_with(prefix))
            {
                return Err(page_error(ShardPageError::InvalidToken));
            }
        }
        if prefix.is_some() && page.descending {
            return Err(RestError::illegal_argument(
                "descending shard listings require explicitly named indices",
            ));
        }
        // Reserve list page entries before the first raw catalog read. The
        // worker pool reserves its read buffers and decoding separately.
        req.body().reserve(DESCRIPTOR_BUFFER.saturating_mul(3))?;
        let mut rows = PageRows::default();
        if let Some(prefix) = prefix {
            self.prefix_shard_page(req, prefix, &page, &mut rows)?;
        } else {
            self.named_shard_page(req, expression, &page, &mut rows)?;
        }
        self.send_shards(
            req,
            resp,
            &rows.rows,
            Some(Page {
                entity: "shards",
                next_token: rows.next.as_deref(),
            }),
        )
    }

    fn prefix_shard_page(
        &self,
        req: &mut Request<'_>,
        prefix: &str,
        page: &ShardPage,
        rows: &mut PageRows,
    ) -> Result<(), RestError> {
        let budget = req.body().budget();
        if let Some(after) = &page.after
            && after.shard != END_OF_INDEX
        {
            read_records(
                &self.descriptors,
                &[&after.index],
                &budget,
                self.list_record_bytes,
                false,
                |_, record| rows.append(req, page, record),
            )?;
            if rows.next.is_some() {
                return Ok(());
            }
        }
        let (names, last, _) = self
            .descriptors
            .raw_names_after(
                prefix,
                page.after.as_ref().map(|cursor| cursor.index.as_str()),
                RAW_PAGE_KEYS,
            )
            .map_err(|error| unavailable(&error))?;
        // ALLOC: at most RAW_PAGE_KEYS references into the admitted catalog page.
        let probes: Vec<_> = names
            .iter()
            .map(String::as_str)
            .filter(|name| oss_meta::validate_index_or_alias(name).is_ok())
            .collect();
        if let Some((first, rest)) = probes.split_first() {
            read_records(
                &self.descriptors,
                &[*first],
                &budget,
                self.list_record_bytes,
                false,
                |_, record| rows.append(req, page, record),
            )?;
            if rows.next.is_some() {
                return Ok(());
            }
            read_records(
                &self.descriptors,
                rest,
                &budget,
                self.list_record_bytes,
                false,
                |_, record| rows.append(req, page, record),
            )?;
        }
        if rows.next.is_none()
            && let Some(last) = last
        {
            rows.next = Some(shard_token(&last, 0, END_OF_INDEX));
        }
        Ok(())
    }

    fn named_shard_page(
        &self,
        req: &mut Request<'_>,
        expression: &str,
        page: &ShardPage,
        rows: &mut PageRows,
    ) -> Result<(), RestError> {
        let budget = req.body().budget();
        let selected = Selection::from_expression(&self.descriptors, req, expression)?;
        // ALLOC: at most MAX_TARGETS references to the admitted candidate names.
        let probes: Vec<_> = selected.names.iter().map(String::as_str).collect();
        let mut inspected = selected.inspected;
        let mut members = BTreeSet::new();
        // ALLOC: at most MAX_TARGETS owned entries, admitted by the descriptor readers.
        let mut indices: Vec<Admitted<PageIndex>> = Vec::new();
        read_records(
            &self.descriptors,
            &probes,
            &budget,
            self.list_record_bytes,
            true,
            |_, record| {
                match record {
                    Record::Index(index) => indices.push(index),
                    Record::Alias(alias) => {
                        for name in &alias.value {
                            if selected.names.contains(name) || members.contains(name) {
                                continue;
                            }
                            inspected = inspected.saturating_add(1);
                            if inspected > MAX_TARGETS {
                                return Err(too_many_targets());
                            }
                            oss_meta::validate_index_or_alias(name)
                                .map_err(|error| unavailable(&error.into()))?;
                            req.body().reserve(96usize.saturating_add(name.len()))?;
                            // ALLOC: one alias member's name, admitted above.
                            members.insert(name.clone());
                        }
                    }
                    Record::Other => {}
                }
                Ok(true)
            },
        )?;
        // ALLOC: at most MAX_TARGETS references to the admitted alias members.
        let probes: Vec<_> = members.iter().map(String::as_str).collect();
        read_records(
            &self.descriptors,
            &probes,
            &budget,
            self.list_record_bytes,
            false,
            |_, record| {
                if let Record::Index(index) = record {
                    indices.push(index);
                }
                Ok(true)
            },
        )?;
        indices
            .sort_unstable_by(|a, b| ordered(a.value.key().cmp(&b.value.key()), page.descending));
        for index in indices {
            let index = &index.value;
            if let Some(after) = &page.after
                && ordered(
                    index.key().cmp(&(after.created_at, &after.index)),
                    page.descending,
                ) == Ordering::Less
            {
                continue;
            }
            rows.push(req, page, index)?;
            if rows.next.is_some() {
                break;
            }
        }
        Ok(())
    }
}

fn ordered(order: Ordering, descending: bool) -> Ordering {
    if descending { order.reverse() } else { order }
}

struct PageIndex {
    name: String,
    uuid: String,
    bucket: Option<String>,
    created_at: i64,
    shards: Vec<u32>,
}

impl PageIndex {
    fn bound(record: &IndexRecord<'_>) -> usize {
        let ids = usize::try_from(record.number_of_shards)
            .unwrap_or(0)
            .saturating_mul(8);
        ids.saturating_add(
            record
                .unit_layout
                .map_or(0, |bytes| bytes.len().saturating_mul(16)),
        )
        .saturating_add(record.name.len().saturating_mul(4))
        .saturating_add(record.uuid.len().saturating_mul(4))
        .saturating_add(
            record
                .bucket
                .as_ref()
                .map_or(0, |name| name.len().saturating_mul(4)),
        )
        .saturating_add(512)
    }

    fn from_record(record: &IndexRecord<'_>) -> Self {
        let mut shards = IndexRouting::live_of(record.number_of_shards, record.unit_layout);
        shards.sort_unstable();
        Self {
            // ALLOC: one bounded index name, reserved above.
            name: record.name.to_string(),
            // ALLOC: one bounded index UUID, reserved above.
            uuid: record.uuid.to_string(),
            // ALLOC: one optional bounded bucket name, reserved above.
            bucket: record.bucket.as_deref().map(str::to_owned),
            created_at: record.created_at_millis.max(0),
            shards,
        }
    }

    fn key(&self) -> (i64, &str) {
        (self.created_at, self.name.as_str())
    }
}

#[derive(Default)]
struct PageRows {
    rows: Vec<Row>,
    last_date: i64,
    next: Option<String>,
}

impl PageRows {
    fn append(
        &mut self,
        req: &mut Request<'_>,
        page: &ShardPage,
        record: Record,
    ) -> Result<bool, RestError> {
        if let Record::Index(index) = record {
            self.push(req, page, &index.value)?;
        }
        Ok(self.next.is_none())
    }

    fn push(
        &mut self,
        req: &mut Request<'_>,
        page: &ShardPage,
        index: &PageIndex,
    ) -> Result<(), RestError> {
        let after = page
            .after
            .as_ref()
            .filter(|after| Self::same_index(index, after));
        for &shard in &index.shards {
            if after.is_some_and(|after| shard <= after.shard) {
                continue;
            }
            if self.rows.len() >= page.size {
                if let Some((name, _, _, shard)) = self.rows.last() {
                    self.next = Some(shard_token(name, self.last_date, *shard));
                }
                break;
            }
            // This charge covers the row copy, table cells and escaped response bytes.
            req.body().reserve(
                768usize.saturating_add(
                    index
                        .name
                        .len()
                        .saturating_mul(12)
                        .saturating_add(index.uuid.len().saturating_mul(2))
                        .saturating_add(
                            index
                                .bucket
                                .as_ref()
                                .map_or(0, |name| name.len().saturating_mul(2)),
                        ),
                ),
            )?;
            // ALLOC: one bounded row and its strings, reserved above.
            self.rows.push((
                index.name.clone(),
                index.uuid.clone(),
                index.bucket.clone(),
                shard,
            ));
            self.last_date = index.created_at;
        }
        Ok(())
    }

    fn same_index(index: &PageIndex, after: &ShardCursor) -> bool {
        index.name == after.index && index.created_at == after.created_at
    }
}
