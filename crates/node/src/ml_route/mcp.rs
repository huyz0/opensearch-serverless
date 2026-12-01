//! MCP servers over streamable HTTP: a session is opened on a connector's server, its tools
//! listed or one called, and dropped. `GET connectors/{id}/tools` lists a connector's tools;
//! an agent's `mcp_connectors` parameter makes them its own (see [`oss_ml::mcp`]).
//!
//! Every message is one POST through the outbound client, so the connector's URL is held to
//! the trusted endpoints and the egress policy like a model call. A session lives for one
//! request or one agent run; nothing is kept between them.

use oss_format::DocKind;
use oss_ml::mcp::{self, Entry, Server, Tool};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::predict::answered;
use super::{MlService, bad, now_millis, refuse};

/// A session on one server: its id once the server gave one, and the requests made.
pub(super) struct Session {
    server: Server,
    id: Option<String>,
    next: u64,
    prefix: String,
}

/// The tools an agent takes from its connectors, each with the connector it is called through.
pub(super) struct Found {
    pub(super) tools: Vec<(String, Tool)>,
    pub(super) sessions: Vec<(String, Session)>,
}

fn not_found(id: &str) -> RestError {
    refuse(
        404,
        "status_exception",
        // ALLOC: error path; one message.
        format!("Failed to find connector:{id}"),
    )
}

fn server_error(reason: &str) -> RestError {
    // ALLOC: error path; one message.
    refuse(500, "status_exception", reason.to_owned())
}

impl MlService {
    /// A session on connector `id`'s server, initialised.
    fn mcp_open(&self, id: &str, marker: &mut [u8], doc: &mut [u8]) -> Result<Session, RestError> {
        let stored = self
            .stored_in(DocKind::MlConnectors, id, marker, doc)?
            .ok_or_else(|| not_found(id))?;
        let server = mcp::server(&stored, self.master_key()?).map_err(answered)?;
        let mut session = Session {
            server,
            id: None,
            next: 0,
            // ALLOC: one short id a session.
            prefix: format!("{:x}", now_millis() & 0xffff_ffff),
        };
        self.mcp_send(&mut session, "initialize", Some(mcp::initialize_params()))?;
        self.mcp_notify(&mut session, "notifications/initialized")?;
        Ok(session)
    }

    fn mcp_post(
        &self,
        session: &mut Session,
        body: Vec<u8>,
    ) -> Result<super::outbound::Answer, RestError> {
        if !self.trusted.allows(&session.server.url) {
            return Err(bad(
                "Connector URL is not matching the trusted connector endpoint regex",
            ));
        }
        let mut headers = session.server.headers.clone();
        headers.push((
            "Accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        ));
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        if let Some(id) = &session.id {
            headers.push(("Mcp-Session-Id".to_owned(), id.clone()));
            headers.push((
                "MCP-Protocol-Version".to_owned(),
                mcp::PROTOCOL_VERSION.to_owned(),
            ));
        }
        let answer = self
            .outbound
            .send("POST", &session.server.url, &headers, body)
            .map_err(answered)?;
        if answer.status >= 400 {
            return Err(server_error(&format!(
                "MCP server answered HTTP {}",
                answer.status
            )));
        }
        if answer.session.is_some() {
            session.id.clone_from(&answer.session);
        }
        Ok(answer)
    }

    fn mcp_notify(&self, session: &mut Session, method: &str) -> Result<(), RestError> {
        self.mcp_post(session, mcp::message(None, method, None))
            .map(|_| ())
    }

    /// The `result` of `method` on the server.
    fn mcp_send(
        &self,
        session: &mut Session,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, RestError> {
        let id = format!("{}-{}", session.prefix, session.next);
        session.next = session.next.saturating_add(1);
        let answer = self.mcp_post(session, mcp::message(Some(&id), method, params))?;
        mcp::reply(&answer.body, &id).map_err(|e| server_error(&e))
    }

    /// `GET /connectors/{connector_id}/tools`.
    pub(crate) fn connector_tools(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::connector_id(req)?;
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let mut session = self.mcp_open(&id, &mut marker, &mut doc)?;
        let listed = self.mcp_send(&mut session, "tools/list", Some(json!({})))?;
        let out: Vec<Value> = mcp::tools(&listed)
            .iter()
            .map(|t| mcp::listing(t, mcp::HTTP_TOOL))
            .collect();
        resp.send(200, JSON, json!({"tools": out}).to_string().as_bytes())
    }

    /// The tools of the connectors in `raw` (an agent's `mcp_connectors`), and the sessions
    /// to call them through. A connector that cannot be reached adds no tools; one that is
    /// refused by a bound is not hidden.
    pub(super) fn mcp_resolve(&self, raw: &str, marker: &mut [u8], doc: &mut [u8]) -> Found {
        let mut found = Found {
            tools: Vec::new(),
            sessions: Vec::new(),
        };
        for entry in mcp::entries(raw) {
            let Entry { id, .. } = &entry;
            let Ok(mut session) = self.mcp_open(id, marker, doc) else {
                continue;
            };
            let Ok(listed) = self.mcp_send(&mut session, "tools/list", Some(json!({}))) else {
                continue;
            };
            for tool in mcp::select(mcp::tools(&listed), &entry) {
                if !found.tools.iter().any(|(_, t)| t.name == tool.name) {
                    found.tools.push((id.clone(), tool));
                }
            }
            found.sessions.push((id.clone(), session));
        }
        found
    }

    /// Calls `tool` on connector `id`'s session with the model's `arguments`: the content
    /// as JSON text.
    pub(super) fn mcp_call(
        &self,
        found: &mut Found,
        id: &str,
        tool: &str,
        arguments: &str,
    ) -> Result<String, RestError> {
        let args = mcp::arguments(arguments).map_err(bad)?;
        let session = found
            .sessions
            .iter_mut()
            .find(|(c, _)| c == id)
            .map(|(_, s)| s)
            .ok_or_else(|| not_found(id))?;
        let mut params = Map::new();
        params.insert("name".into(), Value::String(tool.to_owned()));
        params.insert("arguments".into(), Value::Object(args));
        let result = self.mcp_send(session, "tools/call", Some(Value::Object(params)))?;
        Ok(mcp::call_content(&result))
    }
}
