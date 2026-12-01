//! docs/specs/ml-commons slice 5f: MCP connectors over streamable HTTP: the tools of a
//! connector's server listed, and an agent's `mcp_connectors` taken as its own tools.

use oss_node::ml_route::AgentLimits;
use serde_json::{Value, json};

use super::ml_agent_chat::{OPENAI, answer, chat_llm, execute};
use super::ml_agent_run::{Rig, agent_of, call, ok, refused, rig_ports, rig_with};
use super::ml_predict::{Fixture, Seen};

/// An MCP server: `add` answers 5, `stream` answers as an event stream, `boom` is an error.
fn server() -> Fixture {
    Fixture::start(Box::new(|seen: &Seen| {
        let msg: Value = serde_json::from_str(&seen.body).unwrap_or(Value::Null);
        let id = msg["id"].clone();
        let reply = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
        match msg["method"].as_str().unwrap_or_default() {
            "initialize" => (200, reply(json!({"protocolVersion": "2025-11-25"})).to_string()),
            "tools/list" => (
                200,
                reply(json!({"tools": [
                    {"name": "add", "description": "Adds two numbers",
                        "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}}}},
                    {"name": "plain"},
                    {"name": "stream"},
                    {"name": "boom"},
                ]}))
                .to_string(),
            ),
            "tools/call" => match msg["params"]["name"].as_str().unwrap_or_default() {
                "boom" => (
                    200,
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -1, "message": "no such luck"}})
                        .to_string(),
                ),
                "stream" => (
                    200,
                    format!(
                        "event: message\ndata: {}\n\n",
                        reply(json!({"content": [{"type": "text", "text": "streamed"}]}))
                    ),
                ),
                _ => (
                    200,
                    reply(json!({"content": [{"type": "text", "text": "5"}]})).to_string(),
                ),
            },
            _ => (202, String::new()),
        }
    }))
}

/// A chat model asking once for `tool` (with `{"a":2,"b":3}`), then answering.
fn asking(tool: &'static str) -> Fixture {
    Fixture::start(Box::new(move |seen| {
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let answered = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        let offered = body["tools"]
            .as_array()
            .is_some_and(|t| t.iter().any(|x| x["function"]["name"] == tool));
        if answered || !offered {
            let r = json!({"choices": [{"message": {"role": "assistant", "content": "all done"}}]});
            return (200, r.to_string());
        }
        let args = json!({"a": 2, "b": 3}).to_string();
        let r = json!({"choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "c1", "type": "function",
                "function": {"name": tool, "arguments": args}}]}}]});
        (200, r.to_string())
    }))
}

fn connector(r: &Rig, port: u16, protocol: &str) -> String {
    let def = json!({"name": "m", "description": "d", "version": "1", "protocol": protocol,
        "url": format!("http://127.0.0.1:{port}"),
        "credential": {"token": "tk"},
        "headers": {"Authorization": "Bearer ${credential.token}"}});
    ok(&call(r, "POST", "connectors/_create", Some(&def)))["connector_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn mcp_agent(r: &Rig, model: &str, connectors: &Value) -> String {
    agent_of(
        r,
        &json!({"name": "a", "type": "conversational", "description": "d",
            "llm": {"model_id": model, "parameters": {"max_iteration": "5"}},
            "parameters": {"_llm_interface": OPENAI, "mcp_connectors": connectors.to_string()},
            "tools": []}),
    )
}

/// A rig whose chat model asks for `tool`, with an agent over the MCP server's connector
/// (`filters` narrowing its tools); the answer of one run.
fn run_with(tool: &'static str, filters: Value) -> (Value, Fixture, Fixture) {
    let mcp = server();
    let model = asking(tool);
    let r = rig_ports(
        vec![model.port, mcp.port],
        AgentLimits::default(),
        false,
        None,
    );
    let llm = chat_llm(&r, model.port);
    let id = connector(&r, mcp.port, "mcp_streamable_http");
    let entry = json!([{"mcp_connector_id": id, "tool_filters": filters,
        "tool_descriptions": [{"add": "Sums things"}]}]);
    let agent = mcp_agent(&r, &llm, &entry);
    let out = ok(&execute(&r, &agent, &json!({"question": "add 2 and 3"})));
    (out, mcp, model)
}

#[test]
fn a_connectors_tools_are_listed_with_the_session_it_opened() {
    let mcp = server();
    let r = rig_with(mcp.port, AgentLimits::default(), false, None);
    let id = connector(&r, mcp.port, "mcp_streamable_http");
    let out = ok(&call(&r, "GET", &format!("connectors/{id}/tools"), None));
    let tools = out["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 4, "{out}");
    assert_eq!(tools[0]["name"], "add");
    assert_eq!(tools[0]["type"], "McpStreamableHttpTool");
    assert_eq!(tools[0]["description"], "Adds two numbers");
    assert_eq!(
        tools[0]["input_schema"],
        r#"{"properties":{"a":{"type":"number"}},"type":"object"}"#
    );
    assert_eq!(
        tools[1]["description"],
        "A tool from MCP Streamable HTTP Server"
    );
    assert_eq!(tools[1]["input_schema"], "{}");
    let seen = mcp.requests();
    let methods: Vec<String> = seen
        .iter()
        .map(|s| serde_json::from_str::<Value>(&s.body).unwrap()["method"].to_string())
        .collect();
    assert_eq!(
        methods,
        [
            r#""initialize""#,
            r#""notifications/initialized""#,
            r#""tools/list""#
        ]
    );
    let header = |s: &Seen, k: &str| {
        s.headers
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        header(&seen[0], "authorization").as_deref(),
        Some("Bearer tk")
    );
    assert_eq!(header(&seen[0], "mcp-session-id"), None);
    assert_eq!(
        header(&seen[2], "mcp-session-id").as_deref(),
        Some("fixture")
    );
    assert_eq!(
        header(&seen[2], "mcp-protocol-version").as_deref(),
        Some("2025-11-25")
    );
    let init: Value = serde_json::from_str(&seen[0].body).unwrap();
    assert_eq!(init["params"]["protocolVersion"], "2025-11-25");
}

#[test]
fn listing_refuses_a_missing_connector_and_an_sse_one() {
    let mcp = server();
    let r = rig_with(mcp.port, AgentLimits::default(), false, None);
    refused(
        &call(&r, "GET", "connectors/nope/tools", None),
        404,
        "Failed to find connector:nope",
    );
    let sse = connector(&r, mcp.port, "mcp_sse");
    refused(
        &call(&r, "GET", &format!("connectors/{sse}/tools"), None),
        501,
        "MCP connectors over SSE are not served by this node yet",
    );
    assert!(mcp.requests().is_empty());
}

#[test]
fn an_agent_calls_a_tool_of_its_connector() {
    let (out, mcp, model) = run_with("add", json!([]));
    assert_eq!(answer(&out), "all done", "{out}");
    let seen = model.requests();
    assert!(
        seen[0].body.contains("\"name\": \"add\""),
        "{}",
        seen[0].body
    );
    assert!(seen[0].body.contains("Sums things"), "{}", seen[0].body);
    assert!(seen[0].body.contains("\"plain\""));
    assert!(
        seen[1].body.contains(r#"[{\"text\":\"5\"}]"#),
        "{}",
        seen[1].body
    );
    let called: Vec<Value> = mcp
        .requests()
        .iter()
        .map(|s| serde_json::from_str::<Value>(&s.body).unwrap())
        .filter(|m| m["method"] == "tools/call")
        .collect();
    assert_eq!(called.len(), 1);
    assert_eq!(called[0]["params"]["name"], "add");
    assert_eq!(called[0]["params"]["arguments"], json!({"a": 2, "b": 3}));
}

#[test]
fn filters_keep_the_tools_whose_whole_name_they_match() {
    let (_, _, model) = run_with("add", json!(["a.*", "st"]));
    let first = &model.requests()[0].body;
    assert!(first.contains("\"name\": \"add\""), "{first}");
    assert!(
        !first.contains("\"plain\"") && !first.contains("\"stream\""),
        "{first}"
    );
}

#[test]
fn an_event_stream_answer_is_read() {
    let (_, _, model) = run_with("stream", json!([]));
    assert!(model.requests()[1].body.contains("streamed"));
}

#[test]
fn a_tool_the_server_refuses_is_told_to_the_model() {
    let (out, _, model) = run_with("boom", json!([]));
    assert_eq!(answer(&out), "all done", "{out}");
    let second = &model.requests()[1].body;
    assert!(
        second.contains("Tool boom failed: no such luck"),
        "{second}"
    );
}

#[test]
fn a_connector_that_cannot_be_reached_adds_no_tools() {
    let model = asking("add");
    let r = rig_with(model.port, AgentLimits::default(), false, None);
    let llm = chat_llm(&r, model.port);
    let dead = connector(&r, 1, "mcp_streamable_http");
    let agent = mcp_agent(
        &r,
        &llm,
        &json!([{"mcp_connector_id": dead}, {"mcp_connector_id": "gone"}, {"x": 1}]),
    );
    let out = ok(&execute(&r, &agent, &json!({"question": "q"})));
    assert_eq!(answer(&out), "all done", "{out}");
    assert_eq!(model.requests().len(), 1);
}

#[test]
fn bad_tool_arguments_are_told_to_the_model_and_calls_are_counted() {
    let mcp = server();
    let model = Fixture::start(Box::new(|seen| {
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let asked = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "tool");
        if asked {
            let r = json!({"choices": [{"message": {"role": "assistant", "content": "all done"}}]});
            return (200, r.to_string());
        }
        let r = json!({"choices": [{"message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "c1", "type": "function",
                "function": {"name": "add", "arguments": "add them up"}}]}}]});
        (200, r.to_string())
    }));
    let limits = AgentLimits {
        max_calls: 1,
        ..AgentLimits::default()
    };
    let r = rig_ports(vec![model.port, mcp.port], limits, false, None);
    let llm = chat_llm(&r, model.port);
    let id = connector(&r, mcp.port, "mcp_streamable_http");
    let agent = mcp_agent(&r, &llm, &json!([{"mcp_connector_id": id}]));
    // One call for the model, so the tool call is past the bound: a refusal, not a story.
    refused(
        &execute(&r, &agent, &json!({"question": "q"})),
        429,
        "The agent run passed its limit of 1 tool calls",
    );
    let r = rig_ports(
        vec![model.port, mcp.port],
        AgentLimits::default(),
        false,
        None,
    );
    let llm = chat_llm(&r, model.port);
    let id = connector(&r, mcp.port, "mcp_streamable_http");
    let agent = mcp_agent(&r, &llm, &json!([{"mcp_connector_id": id}]));
    let out = ok(&execute(&r, &agent, &json!({"question": "q"})));
    assert_eq!(answer(&out), "all done", "{out}");
    let seen = model.requests();
    let told = &seen.last().unwrap().body;
    assert!(told.contains("Unrecognized token 'add'"), "{told}");
}
