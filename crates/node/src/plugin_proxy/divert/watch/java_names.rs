//! The stock cluster's indices as a health check needs them: each index's
//! name, uuid, creation time, whether it is a listed hybrid index, whether
//! a release marks it and whether it has a default pipeline, read in one
//! `GET /_all/_settings/<those settings>` of metadata only.

use oss_doc::mapping::json::{Json, parse};
use oss_mem::{MemoryBudget, Pool, Reservation};

/// The most of the answer a check reads: about 30,000 indices.
pub(crate) const ANSWER_BYTES: usize = 8 << 20;
/// What a check reserves for each byte it may read: the answer and the
/// tree it parses into.
const PARSED_PER_BYTE: usize = 4;

/// The marker a hybrid index listed in the stock cluster carries.
pub(crate) const HYBRID: &str = "index.routing.allocation.require.oss_storage_hybrid";
/// The mark a release in progress sets on the index it releases.
pub(crate) const RELEASE_MARK: &str = "index.routing.allocation.exclude.oss_release";
const CREATED: &str = "index.creation_date";
const UUID: &str = "index.uuid";
const DEFAULT_PIPELINE: &str = "index.default_pipeline";

/// One index the stock cluster holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JavaIndex {
    /// Its name.
    pub name: String,
    /// `index.uuid`.
    pub uuid: String,
    /// `index.creation_date`, on the stock cluster's clock.
    pub created_millis: i64,
    /// Whether it carries the hybrid marker set to `true`.
    pub hybrid: bool,
    /// The release mark it carries, `<uuid>:<release id>`, when not empty.
    pub mark: Option<String>,
    /// Whether it has a default pipeline other than `_none`, which may send
    /// a forwarded document to another index.
    pub default_pipeline: bool,
}

impl JavaIndex {
    /// Whether a release marks it.
    pub(crate) fn releasing(&self) -> bool {
        self.mark.is_some()
    }
}

/// The indices the stock cluster at `origin` holds, hidden and closed
/// included, with the reservation that holds them. What reading and
/// parsing the answer takes is reserved from `budget`'s request-body pool
/// first, and held while the caller keeps the reservation.
///
/// # Errors
///
/// The pool full, Java unreachable or refusing, an answer past
/// [`ANSWER_BYTES`], or one [`read`] refuses.
pub(crate) fn fetch(
    agent: &crate::plugin_proxy::divert::identity::Own,
    origin: &str,
    budget: &MemoryBudget,
) -> Result<(Vec<JavaIndex>, Reservation), String> {
    let held = budget
        .try_reserve(
            Pool::RequestBodies,
            ANSWER_BYTES.saturating_mul(PARSED_PER_BYTE),
        )
        .map_err(|e| format!("the stock cluster's indices cannot be read now: {e}"))?;
    // ALLOC: one URL a check.
    let url = format!(
        "{origin}/_all/_settings/{CREATED},{UUID},{HYBRID},{RELEASE_MARK},{DEFAULT_PIPELINE}\
         ?expand_wildcards=all&flat_settings=true&local=true"
    );
    let mut answer = agent
        .get(&url)
        .call()
        .map_err(|e| format!("the stock cluster's indices: {e}"))?;
    let status = answer.status().as_u16();
    if status != 200 {
        return Err(format!(
            "the stock cluster answered {status} for its indices' settings"
        ));
    }
    // ALLOC: the answer, at most ANSWER_BYTES, reserved above.
    let body = answer
        .body_mut()
        .with_config()
        .limit(u64::try_from(ANSWER_BYTES).unwrap_or(u64::MAX))
        .read_to_vec()
        .map_err(|e| {
            format!("the stock cluster's indices, past {ANSWER_BYTES} bytes or cut short: {e}")
        })?;
    Ok((read(&body)?, held))
}

/// The indices `body`, an answer of `GET /_all/_settings?flat_settings=true`,
/// names. An index without a uuid or a creation time is left out: Java
/// writes both on every index.
///
/// # Errors
///
/// A body that is not such an answer.
pub(crate) fn read(body: &[u8]) -> Result<Vec<JavaIndex>, String> {
    let doc = parse(body)
        .map_err(|e| format!("the stock cluster's indices are not JSON: {}", e.reason))?;
    let Json::Obj(members) = &doc else {
        return Err("the stock cluster's indices are not an object".to_owned());
    };
    // ALLOC: one entry an index the stock cluster holds, bounded by the
    // answer's bytes.
    let mut out = Vec::with_capacity(members.len());
    for (name, index) in members {
        let Some(Json::Obj(settings)) = index.get("settings") else {
            continue;
        };
        let text = |key: &str| {
            settings.iter().find_map(|(k, v)| match v {
                Json::Str(s) if k == key => Some(s.as_str()),
                _ => None,
            })
        };
        let (Some(uuid), Some(created)) = (text(UUID), text(CREATED).and_then(|c| c.parse().ok()))
        else {
            continue;
        };
        out.push(JavaIndex {
            name: name.clone(),
            uuid: uuid.to_owned(),
            created_millis: created,
            hybrid: text(HYBRID).is_some_and(|v| v.eq_ignore_ascii_case("true")),
            mark: text(RELEASE_MARK)
                .filter(|v| !v.is_empty())
                .map(str::to_owned),
            default_pipeline: text(DEFAULT_PIPELINE).is_some_and(|v| v != "_none"),
        });
    }
    Ok(out)
}

#[cfg(test)]
#[path = "java_names_tests.rs"]
mod tests;
