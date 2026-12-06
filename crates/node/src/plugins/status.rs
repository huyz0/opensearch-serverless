//! The plugin status response, streamed through the REST worker's buffer.

use std::io::{self, Write};
use std::sync::Arc;

use oss_ext::breaker::BreakerState;
use oss_rest::{JSON, Length, Response, RestError};
use serde_json::{Value, json, to_writer};

use super::builtin::Builtin;
use super::policy::PolicyTier;
use super::registry::{Plugin, State};
use super::{Dispatcher, Registry};

/// The fields that only depend on what was loaded at start.
pub(super) struct Status {
    plugins: Vec<(Arc<Plugin>, serde_json::Map<String, Value>)>,
}

impl Status {
    pub(super) fn new(registry: &Registry) -> Self {
        Self {
            // ALLOC: one row per policy entry at startup, bounded by the policy and manifest.
            plugins: registry
                .plugins()
                .iter()
                .map(|plugin| (Arc::clone(plugin), fields(plugin)))
                .collect(),
        }
    }

    pub(super) fn send(
        &self,
        resp: &mut Response<'_>,
        builtins: &[(&Builtin, usize)],
        events: &Dispatcher,
    ) -> Result<(), RestError> {
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        out.write_all(b"{\"plugins\":[")?;
        let mut separator = &b""[..];
        for (builtin, routes) in builtins {
            out.write_all(separator)?;
            separator = b",";
            out.write_all(b"{\"id\":")?;
            to_writer(&mut out, builtin.id).map_err(io::Error::other)?;
            write!(
                out,
                ",\"tier\":\"builtin\",\"state\":\"ready\",\"reason\":null,\"breaker\":null,\
                 \"events\":null,\"host_allocs\":null,\"unmetered\":null,\"routes\":{routes}}}"
            )?;
        }
        for (plugin, fields) in &self.plugins {
            out.write_all(separator)?;
            separator = b",";
            write_plugin(&mut out, plugin, fields, events)?;
        }
        out.write_all(b"]}")?;
        out.finish()
    }
}

fn fields(plugin: &Plugin) -> serde_json::Map<String, Value> {
    let (state, reason) = match plugin.state() {
        State::Ready => ("ready", None),
        State::Refused(why) => ("refused", Some(why.as_str())),
    };
    let tier = match plugin.entry().tier {
        PolicyTier::Native => "native",
        PolicyTier::Wasm => "wasm",
        PolicyTier::Grpc => "grpc",
    };
    let mut fields = serde_json::Map::new();
    fields.insert("id".to_owned(), json!(plugin.id()));
    fields.insert("tier".to_owned(), json!(tier));
    fields.insert("state".to_owned(), json!(state));
    fields.insert("reason".to_owned(), json!(reason));
    if let Some(manifest) = plugin.manifest() {
        let points = manifest
            .points()
            .iter()
            .filter_map(|declared| oss_ext::point(declared.name()))
            .map(|point| {
                json!({
                    "name": point.name,
                    "version": point.version,
                    "activation": point.activation().name(),
                })
            })
            .collect();
        fields.insert("points".to_owned(), Value::Array(points));
        let capabilities = manifest
            .capabilities()
            .iter()
            .map(|capability| {
                json!({
                    "name": capability.to_string(),
                    "implemented": plugin.supports(capability),
                })
            })
            .collect();
        fields.insert("capabilities".to_owned(), Value::Array(capabilities));
    }
    fields
}

fn write_plugin(
    out: &mut impl Write,
    plugin: &Plugin,
    fields: &serde_json::Map<String, Value>,
    events: &Dispatcher,
) -> io::Result<()> {
    let breaker = match plugin.guard().state() {
        BreakerState::Closed => "closed",
        BreakerState::Open => "open",
        BreakerState::HalfOpen => "halfopen",
    };
    write!(out, "{{\"breaker\":\"{breaker}\",\"events\":")?;
    if let Some(counts) = events.counts(plugin.id()) {
        write!(
            out,
            "{{\"delivered\":{},\"dropped\":{}}}",
            counts.delivered, counts.dropped
        )?;
    } else {
        out.write_all(b"null")?;
    }
    let metering = plugin.instance().and_then(|instance| instance.metering());
    out.write_all(b",\"host_allocs\":")?;
    to_writer(&mut *out, &metering.map(|m| m.host_allocs)).map_err(io::Error::other)?;
    out.write_all(b",\"unmetered\":")?;
    to_writer(&mut *out, &metering.map(|m| m.unmetered)).map_err(io::Error::other)?;
    for (name, value) in fields {
        out.write_all(b",")?;
        to_writer(&mut *out, name).map_err(io::Error::other)?;
        out.write_all(b":")?;
        to_writer(&mut *out, value).map_err(io::Error::other)?;
    }
    out.write_all(b"}")
}
