//! The stock cluster's side of a release, over its REST API with the
//! caller's credentials: the look at the index, the pack-hold mark, the
//! verified write block, the primaries, and what else refuses a release.
//! Each answer is read within a bound reserved from the request-body pool
//! first.

use oss_doc::mapping::json::{Json, parse, write_str};
use oss_mem::{MemoryBudget, Pool};

use super::super::names::push_name;
use super::java_index::{JavaIndex, look};
use super::ports::{Java, Primary, RELEASE_MARK};

/// The most of an answer other than the look read.
const ANSWER_BYTES: usize = 1 << 20;
/// What a call reserves for each byte it may read: the answer and the tree
/// it parses into.
const PARSED_PER_BYTE: usize = 4;

/// Whether the stock cluster runs the security plugin, as the divert last
/// saw it.
pub type Secured<'a> = Box<dyn Fn() -> Result<bool, String> + Send + Sync + 'a>;

/// The stock cluster at `origin`, asked about `name`.
pub struct JavaHttp<'a> {
    /// The agent, answering every status.
    pub agent: &'a ureq::Agent,
    /// The stock cluster's origin.
    pub origin: &'a str,
    /// The index released.
    pub name: &'a str,
    /// The `authorization` header sent: the route node's own, if any.
    pub authorization: Option<&'a str>,
    /// The pool answers are read within.
    pub budget: &'a MemoryBudget,
    /// Whether the security plugin runs.
    pub secured: Secured<'a>,
}

/// The verb of a call.
#[derive(Clone, Copy)]
pub(super) enum Verb {
    Get,
    Put,
    Post,
    Delete,
}

impl JavaHttp<'_> {
    /// `{origin}/{name}{rest}`, the name escaped.
    pub(super) fn index_url(&self, rest: &str) -> String {
        // ALLOC: one URL a call.
        let mut url = format!("{}/", self.origin);
        push_name(&mut url, self.name);
        url.push_str(rest);
        url
    }

    /// Calls `url` and reads the answer as JSON within [`ANSWER_BYTES`]:
    /// its status and body, `Json::Null` for an empty one.
    pub(super) fn call(
        &self,
        verb: Verb,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<(u16, Json), String> {
        let _held = self
            .budget
            .try_reserve(
                Pool::RequestBodies,
                ANSWER_BYTES.saturating_mul(PARSED_PER_BYTE),
            )
            .map_err(|e| format!("the stock cluster cannot be asked now: {e}"))?;
        let answer = match verb {
            Verb::Get => {
                let mut get = self.agent.get(url);
                if let Some(value) = self.authorization {
                    get = get.header("authorization", value);
                }
                get.call()
            }
            Verb::Put | Verb::Post => {
                let mut put = match verb {
                    Verb::Post => self.agent.post(url),
                    _ => self.agent.put(url),
                }
                .header("content-type", "application/json");
                if let Some(value) = self.authorization {
                    put = put.header("authorization", value);
                }
                put.send(body.unwrap_or_default())
            }
            Verb::Delete => {
                let mut delete = self.agent.delete(url);
                if let Some(value) = self.authorization {
                    delete = delete.header("authorization", value);
                }
                delete.call()
            }
        };
        let mut answer = answer.map_err(|e| format!("the stock cluster: {e}"))?;
        let status = answer.status().as_u16();
        // ALLOC: one answer, at most ANSWER_BYTES, reserved above.
        let text = answer
            .body_mut()
            .with_config()
            .limit(u64::try_from(ANSWER_BYTES).unwrap_or(u64::MAX))
            .read_to_vec()
            .map_err(|e| format!("the stock cluster's answer: {e}"))?;
        if text.iter().all(u8::is_ascii_whitespace) {
            return Ok((status, Json::Null));
        }
        let json = parse(&text).map_err(|e| format!("the stock cluster's answer: {}", e.reason))?;
        Ok((status, json))
    }

    /// An answer that must be `200` with `acknowledged: true`, and each of
    /// `also` true.
    pub(super) fn acknowledged(
        &self,
        what: &str,
        (status, json): (u16, Json),
        also: &[&str],
    ) -> Result<(), String> {
        if status != 200 {
            return Err(format!(
                "the stock cluster answered {status} to {what} [{}]",
                self.name
            ));
        }
        for key in std::iter::once("acknowledged").chain(also.iter().copied()) {
            if json.get(key) != Some(&Json::Bool(true)) {
                return Err(format!(
                    "the stock cluster did not answer [{key}: true] to {what} [{}]",
                    self.name
                ));
            }
        }
        Ok(())
    }
}

impl Java for JavaHttp<'_> {
    fn look(&self) -> Result<Option<JavaIndex>, String> {
        look(
            self.agent,
            self.origin,
            self.name,
            self.authorization,
            self.budget,
        )
    }

    fn mark(&self, value: Option<&str>) -> Result<(), String> {
        // ALLOC: one short settings body.
        let mut body = String::from("{");
        write_str(&mut body, RELEASE_MARK);
        body.push(':');
        match value {
            Some(value) => write_str(&mut body, value),
            None => body.push_str("null"),
        }
        body.push('}');
        let url = self.index_url("/_settings");
        let answer = self.call(Verb::Put, &url, Some(body.as_bytes()))?;
        self.acknowledged("the release mark of", answer, &[])
    }

    fn block(&self) -> Result<(), String> {
        let url = self.index_url("/_block/write");
        let answer = self.call(Verb::Put, &url, None)?;
        let blocked = match answer.1.get("indices") {
            Some(Json::Arr(indices)) => indices.iter().any(|i| {
                i.get("name") == Some(&Json::Str(self.name.to_owned()))
                    && i.get("blocked") == Some(&Json::Bool(true))
            }),
            _ => false,
        };
        self.acknowledged("the write block of", answer, &["shards_acknowledged"])?;
        if !blocked {
            return Err(format!(
                "the stock cluster did not say [{}] is blocked",
                self.name
            ));
        }
        Ok(())
    }

    fn unblock(&self) -> Result<(), String> {
        let url = self.index_url("/_settings");
        let answer = self.call(Verb::Put, &url, Some(br#"{"index.blocks.write":false}"#))?;
        self.acknowledged("lifting the write block of", answer, &[])
    }

    fn primaries(&self) -> Result<Vec<Primary>, String> {
        // ALLOC: one URL a call.
        let mut url = format!("{}/_cat/shards/", self.origin);
        push_name(&mut url, self.name);
        url.push_str("?format=json&h=shard,prirep,state,docs");
        let (status, json) = self.call(Verb::Get, &url, None)?;
        if status != 200 {
            return Err(format!(
                "the stock cluster answered {status} for the shards of [{}]",
                self.name
            ));
        }
        primaries_of(&json)
    }

    fn refusals(&self) -> Result<Vec<String>, String> {
        // ALLOC: the reasons of one refused release, a few messages.
        let mut refused = Vec::new();
        if (self.secured)()? {
            refused.push(
                "the stock cluster runs the security plugin and this route node is not set up to serve beside it"
                    .to_owned(),
            );
        }
        // ALLOC: one URL a call.
        let mut url = format!("{}/_plugins/_ism/explain/", self.origin);
        push_name(&mut url, self.name);
        match self.call(Verb::Get, &url, None)? {
            (200, json) => {
                if managed(&json) {
                    refused.push(format!(
                        "[{}] is managed by an index state management policy",
                        self.name
                    ));
                }
            }
            // The plugin is not installed.
            (400 | 404, _) => {}
            (status, _) => {
                return Err(format!(
                    "the stock cluster answered {status} for the policy of [{}]",
                    self.name
                ));
            }
        }
        // ALLOC: one URL a call.
        let url = format!("{}/_snapshot/_status", self.origin);
        match self.call(Verb::Get, &url, None)? {
            (200, json) => {
                if snapshotting(&json, self.name) {
                    refused.push(format!("[{}] is in a snapshot in progress", self.name));
                }
            }
            (status, _) => {
                return Err(format!(
                    "the stock cluster answered {status} for its snapshots in progress"
                ));
            }
        }
        Ok(refused)
    }

    fn fence(&self, id: &str, of: (&str, &str)) -> Result<(), String> {
        self.put_fence(id, of)
    }

    fn unfence(&self, id: &str) -> Result<(), String> {
        self.drop_fence(id)
    }

    fn delete(&self) -> Result<(), String> {
        self.delete_index()
    }
}

/// The primaries `_cat/shards` lists, in shard order.
///
/// # Errors
///
/// An answer that is not a list of shards, or a shard number missing.
pub fn primaries_of(json: &Json) -> Result<Vec<Primary>, String> {
    let Json::Arr(rows) = json else {
        return Err("the stock cluster's shards are not a list".to_owned());
    };
    // ALLOC: one entry a primary of one index.
    let mut out: Vec<Option<Primary>> = Vec::new();
    for row in rows {
        if row.get("prirep") != Some(&Json::Str("p".to_owned())) {
            continue;
        }
        let shard = match row.get("shard") {
            Some(Json::Str(n)) => n.parse::<usize>().ok(),
            _ => None,
        }
        .filter(|n| *n < rows.len())
        .ok_or("a shard of the stock cluster's has no number")?;
        let started = row.get("state") == Some(&Json::Str("STARTED".to_owned()));
        // Unknown (an unassigned or initializing copy answers null) is
        // never read as none.
        let docs = match row.get("docs") {
            Some(Json::Str(n)) => n.parse::<u64>().ok(),
            _ => None,
        };
        if out.len() <= shard {
            out.resize(shard.saturating_add(1), None);
        }
        if let Some(slot) = out.get_mut(shard) {
            *slot = Some(Primary { started, docs });
        }
    }
    out.into_iter()
        .map(|p| p.ok_or_else(|| "the stock cluster lists no primary of a shard".to_owned()))
        .collect()
}

/// Whether an `_ism/explain` answer says the index is managed.
fn managed(json: &Json) -> bool {
    match json.get("total_managed_indices") {
        Some(Json::Num(n)) => n != "0",
        _ => true,
    }
}

/// Whether a `_snapshot/_status` answer lists `name` in a snapshot.
fn snapshotting(json: &Json, name: &str) -> bool {
    match json.get("snapshots") {
        Some(Json::Arr(snapshots)) => snapshots.iter().any(|s| match s.get("indices") {
            Some(Json::Obj(indices)) => indices.iter().any(|(n, _)| n == name),
            _ => true,
        }),
        _ => true,
    }
}

#[cfg(test)]
#[path = "java_calls_tests.rs"]
pub(super) mod tests;
