//! The route a plugin with no host call names a change through, and the
//! registration of the topics its manifest declares
//! (docs/specs/plugin-change-hint AC-7, AC-8).
//!
//! `POST /_plugins/_serverless/plugins/{plugin}/topics/{topic}/_changed`
//! names one topic changed. It creates nothing: only a topic the plugin's
//! manifest declares, on a plugin that is ready, is accepted, so a client
//! cannot grow the node's registry. It makes no store request: one call into
//! the plugin's coalescing gate, and at most one hint a gap.

use std::sync::Arc;

use oss_ext::host::HostError;
use oss_ext::meta_topics::{TopicSink, valid_name};
use oss_rest::{Exception, Method, Request, Response, RestError, RouteError, Router};

use super::registry::{Registry, State};

const PATH: &str = "/_plugins/_serverless/plugins/{plugin}/topics/{topic}/_changed";
const JSON: &str = "application/json; charset=UTF-8";

fn not_found(reason: &str) -> RestError {
    RestError::exception(404, Exception::new("plugin_topic_not_found", reason))
}

/// Registers the topics every ready plugin's manifest declares, and mounts
/// the route that names one changed. Registration is memory only.
///
/// # Errors
///
/// The router refused the route.
pub fn mount_topics(
    router: Router,
    registry: &Arc<Registry>,
    sink: Arc<dyn TopicSink>,
) -> Result<Router, RouteError> {
    for plugin in registry.plugins() {
        let (State::Ready, Some(manifest)) = (plugin.state(), plugin.manifest()) else {
            continue;
        };
        for name in manifest.topics() {
            // A refusal (the node's registry is full) leaves the plugin on
            // polling for that topic; the route will refuse it too.
            if sink.register(plugin.id(), name).is_err() {
                oss_obs::warn!(
                    "a plugin topic was not registered; it stays on polling",
                    plugin = &plugin.id().to_string(),
                    topic = &name.to_string()
                );
            }
        }
    }
    let registry = Arc::clone(registry);
    router.route(
        Method::Post,
        PATH,
        &["plugin", "topic"],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| -> Result<(), RestError> {
            let plugin = req.path_param("plugin").unwrap_or_default();
            let topic = req.path_param("topic").unwrap_or_default();
            let declared = valid_name(&topic)
                && registry.plugins().iter().any(|p| {
                    p.id() == plugin
                        && matches!(p.state(), State::Ready)
                        && p.manifest()
                            .is_some_and(|m| m.topics().iter().any(|t| *t == *topic))
                });
            if !declared {
                return Err(not_found("the plugin does not declare that topic"));
            }
            match sink.changed(&plugin, &topic) {
                Ok(()) => resp.send(200, JSON, br#"{"acknowledged":true}"#),
                Err(HostError::Invalid) => Err(not_found("the topic is not registered")),
                Err(e) => Err(RestError::exception(
                    e.status(),
                    Exception::new("plugin_topic_refused", "the node refused the change"),
                )),
            }
        },
    )
}
