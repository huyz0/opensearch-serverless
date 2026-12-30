//! The questions a route node asks the stock cluster over HTTP: whether it
//! holds a name and whether an index of it has a default pipeline
//! (`GET /<name>/_settings/index.default_pipeline`, with the client's
//! credentials, or as the route node for a create), and whether it runs the
//! security plugin (`GET /_nodes/_local/plugins`, as the route node), and
//! then which cluster it is (`GET /`'s `cluster_uuid`, as the route node).

use std::sync::Arc;
use std::time::Duration;

use super::Upstream;
use super::holds::{Ask, Asker, Says};
use super::identity::Own;

/// The wait for Java's answer to whether it holds a name.
pub(super) const ASK_TIMEOUT: Duration = Duration::from_secs(10);

/// The most of an answer about a name a question reads: an alias or data
/// stream answers one entry an index behind it, about 70 bytes each, so
/// about 1,800 indices. Parsed, it takes about four times as much, held
/// only while the question runs; questions in flight are bounded by
/// `serverless.stock.max_forwards`.
const NAME_ANSWER_BYTES: u64 = 128 << 10;

/// `GET /<name>/_settings/index.default_pipeline` to the stock cluster,
/// with the client's credentials or as the route node.
pub(super) struct SettingsOfName {
    pub(super) upstream: Arc<Upstream>,
    /// The agent for a client's questions: no identity of the route node's.
    pub(super) agent: ureq::Agent,
    /// The route node's own questions.
    pub(super) own: Own,
}

impl Ask for SettingsOfName {
    fn ask(&self, name: &str, asker: Asker<'_>) -> Says {
        let Some(origin) = self.upstream.origin() else {
            return Says::Unsure;
        };
        // ALLOC: one URL a name asked, at most once a window.
        let mut url = format!("{origin}/");
        super::names::push_name(&mut url, name);
        url.push_str(
            "/_settings/index.default_pipeline?flat_settings=true&expand_wildcards=all&include_defaults=true",
        );
        let get = match asker {
            Asker::Client(Some(value)) => self.agent.get(&url).header("authorization", value),
            Asker::Client(None) => self.agent.get(&url),
            Asker::Route => self.own.get(&url),
        };
        let Ok(mut answer) = get.call() else {
            return Says::Unsure;
        };
        match answer.status().as_u16() {
            200 => {}
            404 => return Says::Lacks,
            status @ (401 | 403) => return Says::Denied(status),
            _ => return Says::Unsure,
        }
        // ALLOC: one answer a name asked, at most NAME_ANSWER_BYTES.
        let body = match answer
            .body_mut()
            .with_config()
            .limit(NAME_ANSWER_BYTES)
            .read_to_vec()
        {
            Ok(body) => body,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Says::TooMany,
            Err(_) => return Says::Unsure,
        };
        default_pipeline(&body)
    }

    fn secured(&self) -> Option<bool> {
        let origin = self.upstream.origin()?;
        // ALLOC: one URL a look, at most once a check period.
        let url = format!("{origin}/_nodes/_local/plugins?filter_path=nodes.*.plugins.name");
        let mut answer = self.own.get(&url).call().ok()?;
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

    fn cluster_uuid(&self) -> Option<Arc<str>> {
        let origin = self.upstream.origin()?;
        // ALLOC: one URL a look, at most once a check period.
        let url = format!("{origin}/");
        let mut answer = self.own.get(&url).call().ok()?;
        if answer.status().as_u16() != 200 {
            return None;
        }
        // ALLOC: one answer a look, at most ROOT_BYTES.
        let body = answer
            .body_mut()
            .with_config()
            .limit(ROOT_BYTES)
            .read_to_vec()
            .ok()?;
        cluster_uuid_of(&body)
    }
}

/// The `cluster_uuid` of a `GET /` answer.
pub(super) fn cluster_uuid_of(body: &[u8]) -> Option<Arc<str>> {
    use oss_doc::mapping::json::{Json, parse};
    match parse(body).ok()?.get("cluster_uuid") {
        // ALLOC: one uuid a look.
        Some(Json::Str(uuid)) if !uuid.is_empty() => Some(Arc::from(uuid.as_str())),
        _ => None,
    }
}

/// The most of Java's `GET /` answer a look reads.
const ROOT_BYTES: u64 = 16 << 10;

/// The most of Java's plugin list a look reads: one node's, the node the
/// upstream reached, since the security plugin runs on every node or none.
const PLUGINS_BYTES: u64 = 64 << 10;

/// What a `200` answer of `GET /<name>/_settings/index.default_pipeline`
/// with `include_defaults` says: [`Says::Reroutes`] naming the first default
/// pipeline set on an index behind the name, other than `_none`, else
/// [`Says::Holds`]. With defaults included, every index Java shows names
/// its default pipeline, set (`settings`) or not (`defaults`, `_none`), and
/// a data stream answers its backing indices. So an answer naming no index
/// (one the credentials may not see), an index naming no pipeline, or a
/// body that is not such an answer is [`Says::Unsure`]: a pipeline cannot
/// be ruled out.
pub(super) fn default_pipeline(body: &[u8]) -> Says {
    use oss_doc::mapping::json::{Json, parse};
    const KEY: &str = "index.default_pipeline";
    let Ok(Json::Obj(indices)) = parse(body) else {
        return Says::Unsure;
    };
    if indices.is_empty() {
        return Says::Unsure;
    }
    for (_, index) in &indices {
        let named = ["settings", "defaults"]
            .iter()
            .find_map(|group| index.get(group).and_then(|g| g.get(KEY)));
        let Some(Json::Str(pipeline)) = named else {
            return Says::Unsure;
        };
        if pipeline != "_none" {
            // ALLOC: one pipeline name an answer, kept a window.
            return Says::Reroutes(std::sync::Arc::from(pipeline.as_str()));
        }
    }
    Says::Holds
}

#[cfg(test)]
#[path = "ask_tests.rs"]
mod tests;
