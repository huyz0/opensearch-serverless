//! The stock dangling inventory over the live serverless fleet.

use std::io::Write;
use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use super::NodesService;
use crate::route_util::refuse;

/// The built-in path reserved before late membership wiring.
pub(crate) const PATH: &str = "/_dangling";

pub(super) fn route(router: Router, service: Arc<NodesService>) -> Result<Router, RouteError> {
    router.route(
        Method::Get,
        PATH,
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.dangling(req, resp),
    )
}

impl NodesService {
    fn dangling(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let nodes = self.source.nodes().ok_or_else(|| {
            refuse(
                503,
                "cluster_state_unavailable",
                "the membership could not be read",
            )
        })?;
        let bytes = self.cluster.len().saturating_mul(6).saturating_add(192);
        req.body().reserve(bytes)?;
        // ALLOC: two node counts and the configured cluster name, reserved above.
        let mut out = Vec::with_capacity(bytes);
        write!(
            out,
            "{{\"_nodes\":{{\"total\":{nodes},\"successful\":{nodes},\"failed\":0}},\"cluster_name\":"
        )?;
        write_json_str(&mut out, &self.cluster)?;
        // The authoritative index state is in object storage. No node has
        // local shard copies that can be imported into that state.
        out.write_all(b",\"dangling_indices\":[]}")?;
        resp.send(200, JSON, &out)
    }
}

#[cfg(all(test, feature = "reader", feature = "writer"))]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use oss_coordinator::cluster::health::IndexInput;
    use oss_ext::CallError;
    use oss_ext::host::{Backend, NoBackend};
    use oss_ext::native::NativeInstance;

    use crate::health_route::HealthSource;

    struct Claimer;

    impl NativeInstance for Claimer {
        fn manifest(&self) -> Vec<u8> {
            br#"{"plugin":{"id":"claimer","version":"1.0.0","api":"1.0"},
                "points":[{"name":"rest","version":1}],
                "routes":[{"method":"GET","path":"/_dangling","action":"read"}]}"#
                .to_vec()
        }

        fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
            panic!("a reserved stock route reached the plugin")
        }
    }

    struct Source;

    impl HealthSource for Source {
        fn nodes(&self) -> Option<usize> {
            Some(1)
        }

        fn index(&self, _: &str) -> IndexInput {
            IndexInput::Missing
        }

        fn members(&self) -> Option<Vec<oss_format::NodeLease>> {
            None
        }
    }

    #[test]
    fn dangling_route_is_reserved_before_plugins_and_mounts_with_membership() {
        let bus = crate::lifecycle_bus::Bus::default();
        let router = crate::plugins::install(
            Router::new(),
            r#"{"plugins":[{"id":"claimer","tier":"native","claim":["/_dangling"]}]}"#,
            &HashMap::from([(
                "claimer".to_owned(),
                Arc::new(Claimer) as Arc<dyn NativeInstance>,
            )]),
            &(Arc::new(NoBackend) as Arc<dyn Backend>),
            || 0,
            &bus,
        )
        .expect("plugin admission");
        assert!(!router.live_routes().contains(&(Some(Method::Get), PATH)));
        let service = Arc::new(NodesService::new(Arc::new(Source), "n1", "test", None));
        let router = route(router, service).expect("membership registers its built-in route");
        assert!(router.live_routes().contains(&(Some(Method::Get), PATH)));
    }
}
