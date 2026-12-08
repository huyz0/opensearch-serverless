//! A reference native plugin that stores opaque preferences for the authenticated caller.

use oss_plugin_sdk::{
    Failure, Host, HostAllocator, HostError, Method, Plugin, PointNames, RestRequest, RestResponse,
    StatePut, Status, export_plugin, serve_rest,
};

const VALUE_LIMIT: usize = 4 * 1024;
const RESPONSE_LIMIT: usize = 8 * 1024;

#[global_allocator]
static ALLOCATOR: HostAllocator = HostAllocator::new();

struct Preferences {
    host: Host,
    points: PointNames,
}

impl Plugin for Preferences {
    const MANIFEST: &'static str = r#"{
        "plugin":{"id":"preferences","version":"1.0.0","api":"1.0","threading":"concurrent","allocator":"host"},
        "points":[{"name":"rest","version":1}],
        "routes":[
            {"method":"GET","path":"/_plugins/preferences/{key}","action":"read","max_in":8192,"max_out":8192},
            {"method":"PUT","path":"/_plugins/preferences/{key}","action":"write","max_in":8192,"max_out":8192},
            {"method":"DELETE","path":"/_plugins/preferences/{key}","action":"delete","max_in":8192,"max_out":8192}
        ],
        "capabilities":["state.read","state.write"],
        "budget":{"state_ops":1},
        "limits":{"memory_bytes":4194304}
    }"#;

    fn start(host: Host) -> Result<Self, Failure> {
        Ok(Self {
            host,
            points: PointNames::parse(Self::MANIFEST)?,
        })
    }

    fn call(&self, point: u32, input: &[u8]) -> Result<Vec<u8>, Failure> {
        match self.points.name(point) {
            Some("rest") => serve_rest(input, VALUE_LIMIT, RESPONSE_LIMIT, |request| {
                self.rest(request)
            }),
            _ => Err(Failure::new(Status::Unsupported, "")),
        }
    }
}

impl Preferences {
    fn rest(&self, mut request: RestRequest) -> Result<RestResponse, Failure> {
        let key_at = request
            .path_params
            .iter()
            .position(|(name, _)| name == "key")
            .ok_or_else(|| Failure::new(Status::InvalidArgument, "missing key"))?;
        let (_, key) = request.path_params.swap_remove(key_at);
        let result = match request.method {
            Method::Get => self
                .host
                .state_get(&key, VALUE_LIMIT)
                .map(|value| match value {
                    Some(value) => (200, value),
                    None => (404, Vec::new()),
                }),
            Method::Put => self
                .host
                .state_put(&StatePut {
                    key,
                    value: request.body,
                    if_absent: false,
                })
                .and_then(|written| {
                    if written {
                        Ok((204, Vec::new()))
                    } else {
                        Err(HostError::Failed)
                    }
                }),
            Method::Delete => self.host.state_delete(&key).map(|removed| {
                let status = if removed { 204 } else { 404 };
                (status, Vec::new())
            }),
            _ => return Err(Failure::new(Status::Unsupported, "unsupported method")),
        };
        let (status, body) = result.unwrap_or_else(|error| (error.status(), Vec::new()));
        Ok(RestResponse {
            status,
            // ALLOC: one fixed response header.
            headers: vec![("content-type".into(), "application/octet-stream".into())],
            body,
        })
    }
}

export_plugin!(Preferences);
