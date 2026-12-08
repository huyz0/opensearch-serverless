//! The plain-text index of stock CAT endpoints served by this node.

use std::io::{Cursor, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

/// The marker, ordering and public parameter names in the OpenSearch 3.10.0 help.
const STOCK: &str = include_str!("cat_help_paths.txt");
const TEXT: &str = "text/plain; charset=UTF-8";

struct CatPath {
    name: &'static str,
    gate: Option<Arc<AtomicBool>>,
}

impl CatPath {
    fn live(&self) -> bool {
        self.gate
            .as_ref()
            .is_none_or(|gate| gate.load(Ordering::Acquire))
    }
}

fn same_path(stock: &str, registered: &str) -> bool {
    stock.split('/').count() == registered.split('/').count()
        && stock
            .split('/')
            .zip(registered.split('/'))
            .all(|(stock, registered)| {
                stock == registered || (stock.starts_with('{') && registered.starts_with('{'))
            })
}

/// The stock CAT paths that are registered when the finished node starts.
#[derive(Default)]
pub(crate) struct Help(OnceLock<Vec<CatPath>>);

impl Help {
    /// Captures the full route set after the rest of the node is assembled.
    pub(crate) fn capture(&self, router: &Router) {
        self.0.get_or_init(|| stock_paths(router));
    }
}

fn stock_paths(router: &Router) -> Vec<CatPath> {
    let gated = router.gated_routes();
    // ALLOC: startup only, at most one entry per stock help line.
    STOCK
        .lines()
        .skip(1)
        .filter_map(|name| {
            gated
                .iter()
                .find(|(method, pattern, _)| {
                    *method == Some(Method::Get) && same_path(name, pattern)
                })
                .map(|(_, _, gate)| CatPath {
                    name,
                    gate: gate.clone(),
                })
        })
        .collect()
}

/// Reserves the built-in help route before extension routes are installed.
pub(crate) fn reserve(router: Router) -> Result<(Router, Arc<Help>), RouteError> {
    let help = Arc::new(Help::default());
    let listing = Arc::clone(&help);
    let router = router.route(
        Method::Get,
        "/_cat",
        &["format"],
        move |request: &mut Request<'_>, response: &mut Response<'_>| {
            for key in ["pretty", "human", "error_trace"] {
                if let Some(value) = request.param(key)
                    && !matches!(value.as_ref(), "" | "true" | "false")
                {
                    // ALLOC: one error bounded by the request parameter.
                    return Err(RestError::illegal_argument(format!(
                        "Failed to parse value [{value}] as only [true] or [false] are allowed."
                    )));
                }
            }
            let mut body = [0u8; STOCK.len()];
            let mut writer = Cursor::new(body.as_mut_slice());
            writer.write_all(b"=^.^=\n")?;
            for path in listing
                .0
                .get()
                .into_iter()
                .flatten()
                .filter(|path| path.live())
            {
                writeln!(writer, "{}", path.name)?;
            }
            let bytes = usize::try_from(writer.position()).unwrap_or(body.len());
            response.send(200, TEXT, &body[..bytes])
        },
    )?;
    Ok((router, help))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    use oss_rest::{Server, ServerConfig};

    #[test]
    fn help_tracks_a_live_switch_and_uses_stock_parameter_names() {
        let gate = Arc::new(AtomicBool::new(false));
        let router = Router::new()
            .gated(Some(Arc::clone(&gate)))
            .route(
                Method::Get,
                "/_cat/aliases/{name}",
                &[],
                |_: &mut Request<'_>, resp: &mut Response<'_>| resp.send(200, TEXT, b""),
            )
            .expect("alias route")
            .gated(None);
        let (router, help) = reserve(router).expect("help route");
        help.capture(&router);
        let limits = BudgetConfig::new(16 << 20)
            .with_pool(Pool::RequestBodies, 16 << 20)
            .expect("fits");
        let budget = MemoryBudget::new(&limits);
        let server = Server::start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            ServerConfig {
                workers: 1,
                max_connections: 4,
                body_buffers: 2,
                ..ServerConfig::default()
            },
            router,
            &budget,
        )
        .expect("starts");
        let local = server.local(&[(Method::Get, "/_cat")]);
        let read = || {
            local
                .call(Method::Get, "/_cat", None, b"")
                .expect("help")
                .body
        };
        assert_eq!(read(), b"=^.^=\n");
        gate.store(true, Ordering::Release);
        assert_eq!(read(), b"=^.^=\n/_cat/aliases/{alias}\n");
        gate.store(false, Ordering::Release);
        assert_eq!(read(), b"=^.^=\n");
    }

    #[cfg(feature = "writer")]
    #[test]
    fn cat_help_reserves_its_route_against_a_configured_plugin() {
        use std::collections::HashMap;

        use oss_ext::CallError;
        use oss_ext::native::NativeInstance;

        struct Claimer;

        impl NativeInstance for Claimer {
            fn manifest(&self) -> Vec<u8> {
                br#"{"plugin":{"id":"claimer","version":"1.0.0","api":"1.0"},
                    "points":[{"name":"rest","version":1}],
                    "routes":[{"method":"GET","path":"/_cat","action":"read"}]}"#
                    .to_vec()
            }

            fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
                Ok(b"plugin reply".to_vec())
            }
        }

        let (router, help) = reserve(Router::new()).expect("built-in help");
        let bus = crate::lifecycle_bus::Bus::default();
        let router = crate::plugins::install(
            router,
            r#"{"plugins":[{"id":"claimer","tier":"native","claim":["/_cat"]}]}"#,
            &HashMap::from([(
                "claimer".to_owned(),
                Arc::new(Claimer) as Arc<dyn NativeInstance>,
            )]),
            &(Arc::new(oss_ext::host::NoBackend) as Arc<dyn oss_ext::host::Backend>),
            || 0,
            &bus,
        )
        .expect("the router installs despite the plugin collision");
        help.capture(&router);
        let limits = BudgetConfig::new(16 << 20)
            .with_pool(Pool::RequestBodies, 16 << 20)
            .expect("fits");
        let server = Server::start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            ServerConfig {
                workers: 1,
                max_connections: 4,
                body_buffers: 2,
                ..ServerConfig::default()
            },
            router,
            &MemoryBudget::new(&limits),
        )
        .expect("starts");
        let method = Method::Get;
        let local = server.local(&[(method, "/_cat")]);
        assert_eq!(
            local.call(method, "/_cat", None, b"").expect("help").body,
            b"=^.^=\n"
        );
        let url = format!(
            "http://{}/_plugins/_serverless/plugins",
            server.local_addr()
        );
        let mut status = ureq::get(&url).call().expect("plugin status");
        let body = status.body_mut().read_to_string().expect("streamed status");
        let json: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(json["plugins"][0]["state"], "refused");
        assert_eq!(
            json["plugins"][0]["reason"],
            "route GET /_cat collides with a built-in route /_cat"
        );
    }
}
