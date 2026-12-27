//! The questions a route node asks the stock cluster over HTTP: whether it
//! holds a name (`HEAD /<name>`, with the client's credentials) and whether
//! it runs the security plugin (`GET /_nodes/_local/plugins`, without any).

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use super::Upstream;
use super::holds::{Ask, Says};

/// The wait for Java's answer to whether it holds a name.
pub(super) const ASK_TIMEOUT: Duration = Duration::from_secs(10);

/// `HEAD /<name>` to the stock cluster, with the client's credentials.
pub(super) struct HeadOfName {
    pub(super) upstream: Arc<Upstream>,
    pub(super) agent: ureq::Agent,
}

impl Ask for HeadOfName {
    fn ask(&self, name: &str, authorization: Option<&str>) -> Says {
        let Some(origin) = self.upstream.origin() else {
            return Says::Unsure;
        };
        // ALLOC: one URL a name asked, at most once a window.
        let mut url = format!("{origin}/");
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+') {
                url.push(char::from(b));
            } else {
                let _ = write!(url, "%{b:02X}");
            }
        }
        let mut head = self.agent.head(&url);
        if let Some(value) = authorization {
            head = head.header("authorization", value);
        }
        match head.call().map(|answer| answer.status().as_u16()) {
            Ok(200) => Says::Holds,
            Ok(404) => Says::Lacks,
            Ok(status @ (401 | 403)) => Says::Denied(status),
            _ => Says::Unsure,
        }
    }

    fn secured(&self) -> Option<bool> {
        let origin = self.upstream.origin()?;
        // ALLOC: one URL a look, at most once a check period.
        let url = format!("{origin}/_nodes/_local/plugins?filter_path=nodes.*.plugins.name");
        let mut answer = self.agent.get(&url).call().ok()?;
        match answer.status().as_u16() {
            // Java asked for credentials: only the security plugin does.
            401 | 403 => Some(true),
            200 => {
                let text = answer
                    .body_mut()
                    .with_config()
                    .limit(PLUGINS_BYTES)
                    .read_to_string()
                    .ok()?;
                Some(text.contains("\"opensearch-security\""))
            }
            _ => None,
        }
    }
}

/// The most of Java's plugin list a look reads: one node's, the node the
/// upstream reached, since the security plugin runs on every node or none.
const PLUGINS_BYTES: u64 = 64 << 10;
