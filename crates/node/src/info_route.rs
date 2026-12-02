//! `GET /` and `HEAD /`: the node's name, its cluster and the OpenSearch
//! version it answers as.
//!
//! Clients read this before anything else: `info()` and `ping()` in the
//! language clients, and the version checks of Dashboards, Logstash, Data
//! Prepper, Fluent Bit and Beats. The body follows `RestMainAction` and
//! `MainResponse#toXContent` (server/src/main/java/org/opensearch/action/main/)
//! at huyz0/OpenSearch@49f238ed. Everything in it is fixed at start, so the
//! answer makes no store request.

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

/// The OpenSearch version this node answers as: the version the Java shell
/// builds on and the compatibility fixtures were recorded from.
pub const STOCK_VERSION: &str = "3.10.0";

/// The Lucene version of the segments the node writes, as stock reports it.
const LUCENE_VERSION: &str = "10.6.0";

/// The oldest version stock 3.x talks to on the transport and reads an index
/// of, as its `MainResponse` reports them.
const MIN_WIRE: &str = "2.19.0";
const MIN_INDEX: &str = "2.0.0";

/// The cluster uuid stock reports before a cluster manager is elected; this
/// cluster has none.
const NO_UUID: &str = "_na_";

/// The tagline stock ends the body with.
const TAGLINE: &str = "The OpenSearch Project: https://opensearch.org/";

/// The answer to `GET /`, rendered once.
pub struct InfoService {
    body: Vec<u8>,
}

impl InfoService {
    /// The answer for node `node` of cluster `cluster`.
    #[must_use]
    pub fn new(node: &str, cluster: &str) -> Self {
        Self {
            body: render(node, cluster),
        }
    }

    fn get(&self, _: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        resp.send(200, JSON, &self.body)
    }

    fn head(&self, _: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        resp.send(200, JSON, b"")
    }
}

fn render(node: &str, cluster: &str) -> Vec<u8> {
    // ALLOC: startup only; under 1 KiB.
    let mut out = Vec::with_capacity(640);
    out.extend_from_slice(b"{\"name\":");
    // Writing to a Vec cannot fail.
    let _ = write_json_str(&mut out, node);
    out.extend_from_slice(b",\"cluster_name\":");
    let _ = write_json_str(&mut out, cluster);
    let build = format!(
        "{}{}",
        crate::read_forward::BUILD_PREFIX,
        env!("CARGO_PKG_VERSION")
    );
    let rest = format!(
        concat!(
            ",\"cluster_uuid\":\"{uuid}\",\"version\":{{",
            "\"distribution\":\"opensearch\",\"number\":\"{number}\",",
            "\"build_type\":\"tar\",\"build_hash\":\"{build}\",",
            "\"build_date\":\"1970-01-01T00:00:00Z\",\"build_snapshot\":false,",
            "\"lucene_version\":\"{lucene}\",",
            "\"minimum_wire_compatibility_version\":\"{wire}\",",
            "\"minimum_index_compatibility_version\":\"{index}\"}},",
            "\"tagline\":\"{tagline}\"}}"
        ),
        uuid = NO_UUID,
        number = STOCK_VERSION,
        build = build,
        lucene = LUCENE_VERSION,
        wire = MIN_WIRE,
        index = MIN_INDEX,
        tagline = TAGLINE,
    );
    out.extend_from_slice(rest.as_bytes());
    out
}

/// Registers `GET /` and `HEAD /`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<InfoService>) -> Result<Router, RouteError> {
    let head = Arc::clone(&service);
    router
        .route(
            Method::Get,
            "/",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.get(req, resp),
        )?
        .route(
            Method::Head,
            "/",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| head.head(req, resp),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_has_every_key_clients_read() {
        let body = render("n\"1", "c");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("valid JSON");
        assert_eq!(v["name"], "n\"1");
        assert_eq!(v["cluster_name"], "c");
        assert_eq!(v["cluster_uuid"], "_na_");
        assert_eq!(v["version"]["distribution"], "opensearch");
        assert_eq!(v["version"]["number"], STOCK_VERSION);
        assert_eq!(v["version"]["build_snapshot"], false);
        assert_eq!(v["version"]["lucene_version"], LUCENE_VERSION);
        assert_eq!(v["version"]["minimum_wire_compatibility_version"], MIN_WIRE);
        assert_eq!(
            v["version"]["minimum_index_compatibility_version"],
            MIN_INDEX
        );
        assert!(
            v["version"]["build_hash"]
                .as_str()
                .is_some_and(|h| h.starts_with(crate::read_forward::BUILD_PREFIX))
        );
        assert_eq!(v["tagline"], TAGLINE);
    }
}
