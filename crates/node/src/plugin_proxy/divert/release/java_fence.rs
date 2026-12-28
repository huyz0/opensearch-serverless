//! The stock cluster's side of a release's last steps: the fence that has
//! Java create any index of the released name write-blocked while a late
//! forwarded write may still arrive, and the delete of Java's index.
//!
//! The fence is a composable index template of its own id, so no other
//! release's or operator's setting is read and written back: the highest
//! priority composable template matching a name wins outright over every
//! other, legacy ones included, and Java applies its settings in the same
//! cluster state that creates the index.

use oss_doc::mapping::json::{Json, write_str};

use super::super::names::push_name;
use super::java_calls::{JavaHttp, Verb};

/// The fence's priority: the highest Java takes, so no template outranks
/// it, and one at the same priority matching the name refuses the fence.
const PRIORITY: &str = "9223372036854775807";

/// The bound on Java's manager queue for the delete, so a delete that
/// waited cannot run long after it was asked.
const MASTER_TIMEOUT: &str = "30s";

impl JavaHttp<'_> {
    fn template_url(&self, id: &str) -> String {
        // ALLOC: one URL a call.
        let mut url = format!("{}/_index_template/", self.origin);
        push_name(&mut url, id);
        url
    }

    /// The fence body: the name alone, blocked, named for its release.
    fn fence_body(&self, (release, uuid): (&str, &str)) -> String {
        // ALLOC: one short body.
        let mut body = String::from("{\"index_patterns\":[");
        write_str(&mut body, self.name);
        body.push_str("],\"priority\":");
        body.push_str(PRIORITY);
        body.push_str(
            ",\"template\":{\"settings\":{\"index.blocks.write\":true}},\"_meta\":{\"release\":",
        );
        write_str(&mut body, release);
        body.push_str(",\"uuid\":");
        write_str(&mut body, uuid);
        body.push_str("}}");
        body
    }

    pub(super) fn put_fence(&self, id: &str, of: (&str, &str)) -> Result<(), String> {
        let url = self.template_url(id);
        let body = self.fence_body(of);
        let put = self.call(
            Verb::Put,
            &format!("{url}?create=true"),
            Some(body.as_bytes()),
        )?;
        if put.0 != 200 && !self.fence_is(&url, of)? {
            return Err(format!(
                "the stock cluster answered {} to the release's fence of [{}]: {}",
                put.0,
                self.name,
                reason(&put.1)
            ));
        }
        if put.0 == 200 {
            self.acknowledged("the release's fence of", put, &[])?;
        }
        // Java resolves the name as a create would: the fence must win.
        // ALLOC: one URL.
        let mut simulate = format!("{}/_index_template/_simulate_index/", self.origin);
        push_name(&mut simulate, self.name);
        let (status, json) = self.call(Verb::Post, &simulate, None)?;
        if status != 200 {
            return Err(format!(
                "the stock cluster answered {status} when asked how it would create [{}]",
                self.name
            ));
        }
        if !blocked_in(json.get("template").and_then(|t| t.get("settings"))) {
            return Err(format!(
                "the stock cluster would create [{}] without the release's write block",
                self.name
            ));
        }
        Ok(())
    }

    /// Whether the template at `url` is this release's fence: a put whose
    /// answer was lost, or one put again.
    fn fence_is(&self, url: &str, (release, uuid): (&str, &str)) -> Result<bool, String> {
        let (status, json) = self.call(Verb::Get, url, None)?;
        if status != 200 {
            return Ok(false);
        }
        let ours = |t: &Json| {
            let meta = t.get("index_template").and_then(|i| i.get("_meta"));
            meta.and_then(|m| m.get("release")) == Some(&Json::Str(release.to_owned()))
                && meta.and_then(|m| m.get("uuid")) == Some(&Json::Str(uuid.to_owned()))
        };
        Ok(match json.get("index_templates") {
            Some(Json::Arr(found)) => found.iter().any(ours),
            _ => false,
        })
    }

    pub(super) fn drop_fence(&self, id: &str) -> Result<(), String> {
        match self.call(Verb::Delete, &self.template_url(id), None)? {
            (404, _) => Ok(()),
            answer => self.acknowledged("removing the release's fence of", answer, &[]),
        }
    }

    pub(super) fn delete_index(&self) -> Result<(), String> {
        let url = self.index_url(&format!("?master_timeout={MASTER_TIMEOUT}"));
        match self.call(Verb::Delete, &url, None)? {
            (404, _) => Ok(()),
            answer => self.acknowledged("the delete of", answer, &[]),
        }
    }
}

/// Whether simulated settings, nested or flat, hold `index.blocks.write`
/// true.
fn blocked_in(settings: Option<&Json>) -> bool {
    let Some(settings) = settings else {
        return false;
    };
    let value = settings.get("index.blocks.write").or_else(|| {
        settings.get("index").and_then(|i| {
            i.get("blocks.write")
                .or_else(|| i.get("blocks")?.get("write"))
        })
    });
    matches!(value, Some(Json::Bool(true))) || value == Some(&Json::Str("true".to_owned()))
}

/// Java's reason in an error answer, or nothing.
fn reason(json: &Json) -> String {
    match json.get("error").and_then(|e| e.get("reason")) {
        // ALLOC: error path; one message.
        Some(Json::Str(reason)) => reason.clone(),
        _ => String::new(),
    }
}

#[cfg(test)]
#[path = "java_fence_tests.rs"]
mod tests;
