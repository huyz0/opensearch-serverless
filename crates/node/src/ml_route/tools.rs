//! `GET /tools` and `GET /tools/{name}`: the tools an agent may use, which are fixed by the
//! build, so they are read from memory with no object-store request.

use std::sync::OnceLock;

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::Value;

use super::{MlService, bad, refuse};

/// The tools, as stock 3.10 lists them (the recording's order and wording).
const TOOLS: &str = include_str!("tools.json");

pub(super) fn registry() -> &'static [Value] {
    static PARSED: OnceLock<Vec<Value>> = OnceLock::new();
    PARSED.get_or_init(|| serde_json::from_str(TOOLS).unwrap_or_default())
}

impl MlService {
    /// `GET /tools`.
    pub(crate) fn list_tools(
        &self,
        _req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        resp.send(200, JSON, TOOLS.as_bytes())
    }

    /// `GET /tools/{name}`: the tool without its `attributes`, as stock answers one.
    pub(crate) fn get_tool(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let name = req
            .path_param("tool_name")
            .ok_or_else(|| bad("a tool name is required"))?;
        let mut tool = registry()
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some(name.as_ref()))
            .cloned()
            .ok_or_else(|| {
                refuse(
                    404,
                    "status_exception",
                    // ALLOC: error path; one message.
                    format!("Tool not found: {name}"),
                )
            })?;
        if let Some(object) = tool.as_object_mut() {
            object.remove("attributes");
        }
        resp.send(200, JSON, tool.to_string().as_bytes())
    }
}
