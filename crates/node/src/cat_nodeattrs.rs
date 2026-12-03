//! `GET /_cat/nodeattrs`, `GET /_cat/pending_tasks`, `GET
//! /_cluster/pending_tasks` and `GET /_cat/fielddata[/{fields}]`, in the
//! shape of `RestNodeAttrsAction`, the two `RestPendingClusterTasksAction`s
//! and `RestFielddataAction` (server/src/main/java/org/opensearch/
//! rest/action/) at 3.10.0 (docs/specs/cat-nodeattrs-pending,
//! docs/specs/recovery-shard-stores). None makes a store request.
//!
//! The attributes are the live leases' zones, as `_nodes` draws them. No
//! node manages the cluster, so there is no queue of cluster state updates
//! to list: an index change is a register compare-and-swap made by the node
//! asked.

use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use crate::health_route::HealthSource;
use crate::route_util::{flag, send_table};

/// What the cat routes take: the cat table's options and the hints stock
/// reads.
const PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "full_id",
    "master_timeout",
    "cluster_manager_timeout",
];

/// What `_cat/fielddata` takes: the table's options, `bytes`, and `fields`.
const FIELDDATA_PARAMS: &[&str] = &["format", "v", "h", "s", "help", "local", "bytes", "fields"];

/// The node attribute columns, as `RestNodeAttrsAction#getTableWithHeader`.
const ATTR_COLUMNS: [&str; 8] = ["node", "id", "pid", "host", "ip", "port", "attr", "value"];

const ATTR_DEFAULTS: &[&str] = &["node", "host", "ip", "attr", "value"];

const ATTR_ALIASES: &[(&str, &str)] = &[
    ("name", "node"),
    ("nodeId", "id"),
    ("p", "pid"),
    ("h", "host"),
    ("i", "ip"),
    ("po", "port"),
    ("attr.name", "attr"),
    ("attr.value", "value"),
];

/// The pending task columns, as the cat `RestPendingClusterTasksAction`.
const TASK_COLUMNS: [&str; 4] = ["insertOrder", "timeInQueue", "priority", "source"];

/// The field data columns, as `RestFielddataAction#getTableWithHeader`.
const FIELDDATA_COLUMNS: [&str; 6] = ["id", "host", "ip", "node", "field", "size"];

const FIELDDATA_ALIASES: &[(&str, &str)] =
    &[("h", "host"), ("n", "node"), ("f", "field"), ("s", "size")];

const TASK_ALIASES: &[(&str, &str)] = &[
    ("o", "insertOrder"),
    ("t", "timeInQueue"),
    ("p", "priority"),
    ("s", "source"),
];

/// What the attribute table is drawn from.
struct Attrs {
    source: Arc<dyn HealthSource>,
    local: String,
}

impl Attrs {
    fn nodeattrs(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let mut table = Table::new(ATTR_COLUMNS)
            .with_defaults(ATTR_DEFAULTS)
            .with_aliases(ATTR_ALIASES);
        let pid = std::process::id().to_string();
        for lease in self.source.members().unwrap_or_default() {
            let Some(zone) = lease.zone() else {
                continue;
            };
            let (host, port) = lease.address.rsplit_once(':').map_or(("", ""), |(h, p)| {
                (h.trim_start_matches('[').trim_end_matches(']'), p)
            });
            let own = lease.node_id == self.local;
            // ALLOC: eight short cells an attribute, one a live node.
            table.row_opt([
                Some(lease.display_name().to_owned()),
                Some(lease.node_id.clone()),
                own.then(|| pid.clone()),
                Some(host.to_owned()),
                Some(host.to_owned()),
                Some(port.to_owned()),
                Some("zone".to_owned()),
                Some(zone.to_owned()),
            ]);
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }
}

fn cat_pending(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let format = req.param("format");
    let verbose = flag(req, "v", false);
    let mut table = Table::new(TASK_COLUMNS).with_aliases(TASK_ALIASES);
    table
        .shape(req.param("h").as_deref(), req.param("s").as_deref())
        .map_err(RestError::illegal_argument)?;
    send_table(resp, &table.answer(format.as_deref(), verbose, None))
}

/// No node keeps field data on the heap, so the table has no rows.
fn cat_fielddata(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let format = req.param("format");
    let verbose = flag(req, "v", false);
    let mut table = Table::new(FIELDDATA_COLUMNS).with_aliases(FIELDDATA_ALIASES);
    table
        .shape(req.param("h").as_deref(), req.param("s").as_deref())
        .map_err(RestError::illegal_argument)?;
    send_table(resp, &table.answer(format.as_deref(), verbose, None))
}

fn cluster_pending(_req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, b"{\"tasks\":[]}")
}

/// Registers the five routes, answering as node `local` over `source`'s
/// leases.
///
/// # Errors
///
/// A route registered twice.
pub(crate) fn routes(
    router: Router,
    source: Arc<dyn HealthSource>,
    local: &str,
) -> Result<Router, RouteError> {
    let service = Arc::new(Attrs {
        source,
        local: local.to_owned(),
    });
    router
        .route(
            Method::Get,
            "/_cat/nodeattrs",
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.nodeattrs(req, resp),
        )?
        .route(Method::Get, "/_cat/pending_tasks", PARAMS, cat_pending)?
        .route(
            Method::Get,
            "/_cat/fielddata",
            FIELDDATA_PARAMS,
            cat_fielddata,
        )?
        .route(
            Method::Get,
            "/_cat/fielddata/{fields}",
            FIELDDATA_PARAMS,
            cat_fielddata,
        )?
        .route(
            Method::Get,
            "/_cluster/pending_tasks",
            &["local", "master_timeout", "cluster_manager_timeout"],
            cluster_pending,
        )
}
