//! `GET /_cat/plugins`: the plugins the answering node serves.
//!
//! Follows `RestPluginsAction` (server/src/main/java/org/opensearch/rest/
//! action/cat/) at huyz0/OpenSearch@49f238ed for its columns and their
//! names. Stock lists a row for every plugin on every node; here a row is
//! one built-in plugin the answering node serves now, named by the stock
//! plugin it stands for. Every node of a role serves the same built-ins, so
//! the answer does not grow with the cluster, and it makes no store request:
//! the node is named as `GET /` names it. Policy plugins
//! (WASM, native, gRPC) have no stock name and are listed by the plugin
//! system's status route instead.

use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_rest::{Method, Request, Response, RestError, RouteError, RouteRegistration, Router};

use crate::info_route::STOCK_VERSION;
use crate::route_util::{flag, send_table};

/// The path this answers.
pub const CAT_PLUGINS_PATH: &str = "/_cat/plugins";

/// `_cat/plugins`'s columns.
const COLUMNS: [&str; 5] = ["id", "name", "component", "version", "description"];

/// The columns drawn when `h` names none: stock hides `id` and `description`.
const DEFAULTS: &[&str] = &["name", "component", "version"];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("n", "name"),
    ("c", "component"),
    ("v", "version"),
    ("d", "description"),
];

/// What the route takes: the cat table's options and the hints stock reads.
const PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "bytes",
    "time",
    "master_timeout",
    "cluster_manager_timeout",
];

/// What the answer is drawn from.
struct CatPlugins {
    /// Every route the node registered, with its switch.
    routes: Vec<RouteRegistration>,
    /// The answering node, both its id and its name, as `GET /` names it.
    local: String,
}

impl CatPlugins {
    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        // Stock plugins carry the distribution's version and a fourth part.
        let version = format!("{STOCK_VERSION}.0");
        let mut table = Table::new(COLUMNS)
            .with_defaults(DEFAULTS)
            .with_aliases(ALIASES);
        for (builtin, _) in super::assemble::served(&self.routes) {
            // ALLOC: five short cells a built-in plugin, a fixed set.
            table.row([
                self.local.clone(),
                self.local.clone(),
                builtin.component.to_owned(),
                version.clone(),
                format!("{} (built in)", builtin.component),
            ]);
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }
}

/// The built-in plugins `routes` serve now: the stock plugin's name and its
/// description, as `GET /_nodes` lists them for the node.
pub(crate) fn served_names(routes: &[RouteRegistration]) -> Vec<(&'static str, String)> {
    // ALLOC: one entry a built-in plugin, a fixed set.
    super::assemble::served(routes)
        .into_iter()
        .map(|(builtin, _)| {
            (
                builtin.component,
                format!("{} (built in)", builtin.component),
            )
        })
        .collect()
}

/// Registers `GET /_cat/plugins` over the routes `router` holds now, so it
/// is called once every built-in plugin is mounted, answering as node
/// `local`.
///
/// # Errors
///
/// The route is registered twice.
pub fn cat_routes(router: Router, local: &str) -> Result<Router, RouteError> {
    let service = Arc::new(CatPlugins {
        routes: router.registrations().collect(),
        local: local.to_owned(),
    });
    router.route(
        Method::Get,
        CAT_PLUGINS_PATH,
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
    )
}
