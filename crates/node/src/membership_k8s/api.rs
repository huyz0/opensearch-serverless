//! The API server's side: the requests and what an answer says.

use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use oss_cluster::provider::Candidate;
use serde_json::Value;
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{PemItem, RootCerts, TlsConfig, parse_pem};

use super::Settings;

/// The most a list answer may be read to: an endpoint slice holds at most 1,000 endpoints.
const MAX_LIST_BYTES: u64 = 16 << 20;

/// The most a token or CA file may hold.
const MAX_FILE_BYTES: u64 = 1 << 20;

/// How a watch ended.
#[derive(Debug, PartialEq, Eq)]
pub enum WatchEnd {
    /// An endpoint changed: list again.
    Changed,
    /// The server ended it (its `timeoutSeconds`) without a change.
    Closed,
    /// The API refused a watch (403 or 404): list on a period instead.
    Refused,
    /// An error event, `410 Gone` or any failure: list again after a backoff.
    Failed,
}

/// What a list found.
pub struct Listed {
    /// The ready endpoints.
    pub candidates: Vec<Candidate>,
    /// Where to start a watch from.
    pub resource_version: String,
}

/// The requests of one service's endpoint slices.
pub struct Api {
    agent: Agent,
    settings: Settings,
}

impl Api {
    /// A client that trusts the CA file when there is one, else the public roots.
    ///
    /// # Errors
    ///
    /// A message when the CA file cannot be read or holds no certificate.
    pub fn new(settings: Settings, watch_for: Duration) -> Result<Self, String> {
        let mut config = Config::builder()
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(watch_for.saturating_add(Duration::from_secs(30))));
        if let Some(path) = &settings.ca_file {
            let pem = read_small(path)?.into_bytes();
            let roots = roots(&pem)?;
            config = config.tls_config(TlsConfig::builder().root_certs(roots).build());
        }
        Ok(Self {
            agent: Agent::new_with_config(config.build()),
            settings,
        })
    }

    fn url(&self, query: &str) -> String {
        let s = &self.settings;
        // The service's own label, and any more the operator asks for.
        let extra = s
            .label_selector
            .as_deref()
            .map_or_else(String::new, |l| format!("%2C{}", encode_selector(l)));
        format!(
            "{}/apis/discovery.k8s.io/v1/namespaces/{}/endpointslices?labelSelector=kubernetes.io/service-name%3D{}{extra}{query}",
            s.api.trim_end_matches('/'),
            s.namespace,
            s.service
        )
    }

    fn token(path: &std::path::Path) -> Result<String, String> {
        read_small(path).map(|t| t.trim().to_owned())
    }

    /// Lists the service's slices.
    ///
    /// # Errors
    ///
    /// A message for a failed request, a refusal or an answer that is not a list.
    pub fn slices(&self) -> Result<Listed, String> {
        let token = Self::token(&self.settings.token_file)?;
        let mut response = self
            .agent
            .get(&self.url(""))
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("the API answered {}", response.status()));
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_LIST_BYTES)
            .read_to_vec()
            .map_err(|e| e.to_string())?;
        parse_list(
            &body,
            &self.settings.port_name,
            self.settings.pod_is_node_id,
        )
    }

    /// Watches from `resource_version` until something changes.
    pub fn watch(&self, resource_version: &str, seconds: u64) -> WatchEnd {
        let Ok(token) = Self::token(&self.settings.token_file) else {
            return WatchEnd::Failed;
        };
        let query = format!(
            "&watch=true&timeoutSeconds={seconds}&resourceVersion={resource_version}&allowWatchBookmarks=true"
        );
        let Ok(mut response) = self
            .agent
            .get(&self.url(&query))
            .header("Authorization", &format!("Bearer {token}"))
            .call()
        else {
            return WatchEnd::Failed;
        };
        match response.status().as_u16() {
            200 => {}
            403 | 404 => return WatchEnd::Refused,
            _ => return WatchEnd::Failed,
        }
        let reader = BufReader::new(response.body_mut().as_reader());
        for line in reader.lines() {
            let Ok(line) = line else {
                return WatchEnd::Failed;
            };
            match event_kind(&line).as_deref() {
                Some("BOOKMARK") => {}
                None if line.trim().is_empty() => {}
                Some("ADDED" | "MODIFIED" | "DELETED") => return WatchEnd::Changed,
                _ => return WatchEnd::Failed,
            }
        }
        WatchEnd::Closed
    }
}

/// A small file (a token, a CA bundle) read through a bound.
pub(super) fn read_small(path: &std::path::Path) -> Result<String, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let file = std::fs::File::open(path).map_err(fail)?;
    // ALLOC: one file, at most MAX_FILE_BYTES.
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut file = file.take(MAX_FILE_BYTES);
    loop {
        let n = file.read(&mut chunk).map_err(fail)?;
        let Some(read) = chunk.get(..n).filter(|r| !r.is_empty()) else {
            break;
        };
        bytes.extend_from_slice(read);
    }
    String::from_utf8(bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// The `type` of a watch event line.
fn event_kind(line: &str) -> Option<String> {
    let event: Value = serde_json::from_str(line).ok()?;
    event.get("type")?.as_str().map(str::to_owned)
}

/// The CA bundle's certificates as the trust roots.
///
/// # Errors
///
/// A message for a bundle with no certificate or a broken one.
pub fn roots(pem: &[u8]) -> Result<RootCerts, String> {
    let mut certs = Vec::new();
    for item in parse_pem(pem) {
        if let PemItem::Certificate(cert) = item.map_err(|e| e.to_string())? {
            certs.push(cert);
        }
    }
    if certs.is_empty() {
        return Err("the CA file holds no certificate".to_owned());
    }
    Ok(RootCerts::new_with_certs(&certs))
}

/// The ready endpoints of a list answer.
///
/// # Errors
///
/// A message for an answer that is not JSON or has no `items`.
pub fn parse_list(body: &[u8], port_name: &str, pod_is_node_id: bool) -> Result<Listed, String> {
    let list: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let items = list
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "the answer has no items".to_owned())?;
    // ALLOC: one candidate a ready endpoint, bounded by the service's pods.
    let mut candidates = Vec::new();
    for slice in items {
        let port = slice
            .get("ports")
            .and_then(Value::as_array)
            .and_then(|ports| {
                ports
                    .iter()
                    .find(|p| p.get("name").and_then(Value::as_str) == Some(port_name))
                    .or_else(|| ports.first())
            })
            .and_then(|p| p.get("port").and_then(Value::as_u64));
        let Some(port) = port else { continue };
        let endpoints = slice.get("endpoints").and_then(Value::as_array);
        for endpoint in endpoints.into_iter().flatten() {
            let ready = endpoint
                .pointer("/conditions/ready")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let Some(ip) = endpoint
                .get("addresses")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
            else {
                continue;
            };
            if !ready {
                continue;
            }
            let address = if ip.contains(':') {
                format!("[{ip}]:{port}")
            } else {
                format!("{ip}:{port}")
            };
            let node_id = pod_is_node_id
                .then(|| endpoint.pointer("/targetRef/name").and_then(Value::as_str))
                .flatten()
                .map(str::to_owned);
            candidates.push(Candidate { node_id, address });
        }
    }
    let resource_version = list
        .pointer("/metadata/resourceVersion")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(Listed {
        candidates,
        resource_version,
    })
}

/// A label selector as a query value: `,` and `=` and anything unsafe
/// escaped.
fn encode_selector(selector: &str) -> String {
    let mut out = String::with_capacity(selector.len());
    for b in selector.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' => {
                out.push(char::from(b));
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod selector_tests {
    use super::encode_selector;

    #[test]
    fn a_selector_is_escaped_for_the_query() {
        assert_eq!(
            encode_selector("app=state,tier in (a)"),
            "app%3Dstate%2Ctier%20in%20%28a%29"
        );
    }
}
