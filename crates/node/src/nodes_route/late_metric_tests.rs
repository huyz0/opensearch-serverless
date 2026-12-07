use super::*;

use oss_coordinator::cluster::health::IndexInput;
use oss_ext::CallError;
use oss_ext::host::{Backend, NoBackend};
use oss_ext::native::NativeInstance;
use std::collections::HashMap;

struct Claimer(&'static str);

impl NativeInstance for Claimer {
    fn manifest(&self) -> Vec<u8> {
        serde_json::json!({
            "plugin":{"id":"claimer","version":"1.0.0","api":"1.0"},
            "points":[{"name":"rest","version":1}],
            "routes":[{"method":"GET","path":self.0,"action":"read"}]
        })
        .to_string()
        .into_bytes()
    }

    fn call(&self, _: &str, _: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        panic!("the native plugin cannot claim a built-in metric route")
    }
}

struct Source;

impl HealthSource for Source {
    fn nodes(&self) -> Option<usize> {
        Some(0)
    }

    fn index(&self, _: &str) -> IndexInput {
        IndexInput::Missing
    }

    fn members(&self) -> Option<Vec<oss_format::NodeLease>> {
        Some(Vec::new())
    }
}

#[test]
fn each_late_metric_route_is_reserved_before_configured_plugins_load() {
    for &path in LATE_METRIC_ROUTES {
        let policy = serde_json::json!({
            "plugins":[{"id":"claimer","tier":"native","claim":["/_nodes","/_cluster/stats"]}]
        })
        .to_string();
        let bus = crate::lifecycle_bus::Bus::default();
        let router = crate::plugins::install(
            Router::new(),
            &policy,
            &HashMap::from([(
                "claimer".to_owned(),
                Arc::new(Claimer(path)) as Arc<dyn NativeInstance>,
            )]),
            &(Arc::new(NoBackend) as Arc<dyn Backend>),
            || 0,
            &bus,
        )
        .expect("plugin admission");
        assert!(!router.live_routes().contains(&(Some(Method::Get), path)));
        let service = Arc::new(NodesService::new(Arc::new(Source), "node", "test", None));
        let router = routes(router, service).expect("late node metrics mount without a collision");
        assert!(router.live_routes().contains(&(Some(Method::Get), path)));
    }
}
