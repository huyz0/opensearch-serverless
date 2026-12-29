//! The release fences the stock cluster holds, as a health check needs
//! them: each fence's template, the name it fences and the release and uuid
//! its `_meta` names, read in one `GET /_index_template/oss-release-*`.

use oss_doc::mapping::json::{Json, parse};
use oss_mem::{MemoryBudget, Pool, Reservation};

/// The most of the answer a check reads. Live fences are bounded by the
/// releases route nodes run at once (8 a node), so this is generous.
pub(crate) const ANSWER_BYTES: usize = 1 << 20;
/// What a check reserves for each byte it may read: the answer and the
/// tree it parses into.
const PARSED_PER_BYTE: usize = 4;
/// The prefix of every fence's template id (`release::java_fence`).
const PREFIX: &str = "oss-release-";

/// One release fence the stock cluster holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fence {
    /// The template's id.
    pub template: String,
    /// The one name it matches.
    pub name: String,
    /// The release its `_meta` names.
    pub release: String,
    /// The uuid its `_meta` names.
    pub uuid: String,
}

/// The fences the stock cluster at `origin` holds, with the reservation
/// that holds them: none when Java answers 404 (no template matches).
///
/// # Errors
///
/// The pool full, Java unreachable or refusing, an answer past
/// [`ANSWER_BYTES`], or one [`read`] refuses.
pub(crate) fn fetch(
    agent: &crate::plugin_proxy::divert::identity::Own,
    origin: &str,
    budget: &MemoryBudget,
) -> Result<(Vec<Fence>, Reservation), String> {
    let held = budget
        .try_reserve(
            Pool::RequestBodies,
            ANSWER_BYTES.saturating_mul(PARSED_PER_BYTE),
        )
        .map_err(|e| format!("the stock cluster's release fences cannot be read now: {e}"))?;
    // ALLOC: one URL a check.
    let url = format!("{origin}/_index_template/{PREFIX}*?local=true");
    let mut answer = agent
        .get(&url)
        .call()
        .map_err(|e| format!("the stock cluster's release fences: {e}"))?;
    match answer.status().as_u16() {
        200 => {}
        404 => return Ok((Vec::new(), held)),
        status => {
            return Err(format!(
                "the stock cluster answered {status} for its release fences"
            ));
        }
    }
    // ALLOC: the answer, at most ANSWER_BYTES, reserved above.
    let body = answer
        .body_mut()
        .with_config()
        .limit(u64::try_from(ANSWER_BYTES).unwrap_or(u64::MAX))
        .read_to_vec()
        .map_err(|e| {
            format!(
                "the stock cluster's release fences, past {ANSWER_BYTES} bytes or cut short: {e}"
            )
        })?;
    Ok((read(&body)?, held))
}

/// The fences `body`, an answer of `GET /_index_template/<pattern>`, holds.
/// A template not named for a release, or not matching exactly one name
/// with a release and uuid in its `_meta`, is not a fence and is left out.
///
/// # Errors
///
/// A body that is not such an answer.
pub(crate) fn read(body: &[u8]) -> Result<Vec<Fence>, String> {
    let doc = parse(body).map_err(|e| {
        format!(
            "the stock cluster's release fences are not JSON: {}",
            e.reason
        )
    })?;
    let Some(Json::Arr(templates)) = doc.get("index_templates") else {
        return Err("the stock cluster's templates answer names no templates".to_owned());
    };
    let text = |v: Option<&Json>| match v {
        Some(Json::Str(s)) => Some(s.clone()),
        _ => None,
    };
    // ALLOC: one entry a fence, bounded by the answer's bytes.
    let mut out = Vec::with_capacity(templates.len());
    for t in templates {
        let Some(template) = text(t.get("name")).filter(|n| n.starts_with(PREFIX)) else {
            continue;
        };
        let body = t.get("index_template");
        let name = match body.and_then(|b| b.get("index_patterns")) {
            Some(Json::Arr(patterns)) if patterns.len() == 1 => text(patterns.first()),
            _ => None,
        };
        let meta = body.and_then(|b| b.get("_meta"));
        let (Some(name), Some(release), Some(uuid)) = (
            name,
            text(meta.and_then(|m| m.get("release"))),
            text(meta.and_then(|m| m.get("uuid"))),
        ) else {
            continue;
        };
        out.push(Fence {
            template,
            name,
            release,
            uuid,
        });
    }
    Ok(out)
}

#[cfg(test)]
#[path = "java_fences_tests.rs"]
mod tests;
