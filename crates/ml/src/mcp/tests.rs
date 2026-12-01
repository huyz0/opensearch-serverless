use serde_json::{Map, Value, json};

use super::*;
use crate::credentials;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[test]
fn resolves_endpoints() {
    assert_eq!(
        resolve("https://h.example", "/mcp/"),
        "https://h.example/mcp/"
    );
    assert_eq!(
        resolve("https://h.example/a/b", "/mcp/"),
        "https://h.example/mcp/"
    );
    assert_eq!(
        resolve("https://h.example/a/b", "c"),
        "https://h.example/a/c"
    );
    assert_eq!(resolve("https://h.example", "c"), "https://h.example/c");
    assert_eq!(
        resolve("https://h.example", "https://o.example/x"),
        "https://o.example/x"
    );
}

#[test]
fn server_fills_headers_and_default_endpoint() {
    let key = credentials::new_master_key().unwrap();
    let sealed = credentials::seal(&key, "s3cret").unwrap();
    let stored = obj(json!({
        "protocol": "mcp_streamable_http",
        "url": "https://mcp.example",
        "credential": {"token": sealed},
        "parameters": {"tenant": "t1"},
        "headers": {"Authorization": "Bearer ${credential.token}", "X-T": "${parameters.tenant}"},
    }));
    let s = server(&stored, &key).unwrap();
    assert_eq!(s.url, "https://mcp.example/mcp/");
    assert!(
        s.headers
            .contains(&("Authorization".into(), "Bearer s3cret".into()))
    );
    assert!(s.headers.contains(&("X-T".into(), "t1".into())));
    let mut custom = stored.clone();
    custom.insert("parameters".into(), json!({"endpoint": "/rpc"}));
    assert_eq!(
        server(&custom, &key).unwrap().url,
        "https://mcp.example/rpc"
    );
}

#[test]
fn server_refuses_other_protocols_and_bad_credentials() {
    let key = credentials::new_master_key().unwrap();
    let sse = obj(json!({"protocol": "mcp_sse", "url": "https://h"}));
    assert_eq!(server(&sse, &key).unwrap_err().status, 501);
    let http = obj(json!({"protocol": "http", "url": "https://h"}));
    assert_eq!(server(&http, &key).unwrap_err().status, 400);
    let nourl = obj(json!({"protocol": "mcp_streamable_http"}));
    assert_eq!(server(&nourl, &key).unwrap_err().status, 400);
    let bad = obj(
        json!({"protocol": "mcp_streamable_http", "url": "https://h", "credential": {"a": "zz"}}),
    );
    let err = server(&bad, &key).unwrap_err();
    assert_eq!(err.status, 500);
    assert!(!err.reason.contains("zz"));
}

#[test]
fn messages_carry_id_only_for_requests() {
    let r: Value =
        serde_json::from_slice(&message(Some("a-1"), "tools/list", Some(json!({})))).unwrap();
    assert_eq!(r["id"], "a-1");
    assert_eq!(r["jsonrpc"], "2.0");
    let n: Value =
        serde_json::from_slice(&message(None, "notifications/initialized", None)).unwrap();
    assert!(n.get("id").is_none() && n.get("params").is_none());
    assert_eq!(initialize_params()["protocolVersion"], PROTOCOL_VERSION);
}

#[test]
fn reads_json_and_event_replies() {
    let json_body = r#"{"jsonrpc":"2.0","id":"x","result":{"a":1}}"#;
    assert_eq!(reply(json_body, "x").unwrap(), json!({"a": 1}));
    let stream = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\r\n\r\ndata: {\"id\":\"x\",\n\ndata: {\"id\":\"x\",\"result\":{\"b\":2}}\n\n";
    assert_eq!(reply(stream, "x").unwrap(), json!({"b": 2}));
    assert_eq!(
        reply("data: {\"id\":\"y\",\"result\":{}}\n", "x").unwrap_err(),
        "MCP server sent no answer"
    );
    assert!(reply("", "x").is_err());
}

#[test]
fn replies_name_the_servers_error() {
    let e = r#"{"id":"x","error":{"code":-32602,"message":"Unknown tool"}}"#;
    assert_eq!(reply(e, "x").unwrap_err(), "Unknown tool");
    let e = r#"{"id":"x","error":{"code":-1}}"#;
    assert_eq!(reply(e, "x").unwrap_err(), r#"{"code":-1}"#);
    assert_eq!(reply(r#"{"id":"x"}"#, "x").unwrap(), Value::Null);
    assert!(reply("{oops", "x").is_err());
}

#[test]
fn lists_tools_with_defaults() {
    let result = json!({"tools": [
        {"name": "add", "description": "Adds", "inputSchema": {"type": "object"}},
        {"name": "bare"},
    ]});
    let t = tools(&result);
    assert_eq!(t[0].description, "Adds");
    assert_eq!(t[0].input_schema, r#"{"type":"object"}"#);
    assert_eq!(t[1].description, HTTP_DESCRIPTION);
    assert_eq!(t[1].input_schema, "{}");
    assert!(tools(&json!({})).is_empty());
    assert_eq!(listing(&t[1], HTTP_TOOL)["type"], HTTP_TOOL);
    assert!(is_tool(SSE_TOOL) && !is_tool("MLModelTool"));
}

#[test]
fn call_content_drops_types_and_nulls() {
    let r = json!({"content": [{"type": "text", "text": "5", "meta": null}, "raw"]});
    assert_eq!(call_content(&r), r#"[{"text":"5"},"raw"]"#);
    assert_eq!(call_content(&json!({})), "[]");
}

#[test]
fn arguments_refuse_non_json_as_the_parser_does() {
    assert_eq!(arguments(r#"{"a":1}"#).unwrap()["a"], 1);
    assert!(arguments("[1]").unwrap().is_empty());
    let e = arguments("add the numbers").unwrap_err();
    assert!(e.starts_with("Unrecognized token 'add': was expecting"));
    assert!(
        arguments("???")
            .unwrap_err()
            .starts_with("Unrecognized token '???'")
    );
}

#[test]
fn entries_and_selection() {
    let raw = r#"[{"mcp_connector_id":"c1","tool_filters":["^a.*","b"],"tool_descriptions":[{"add":"Adds two","b":""}]},{"x":1},{"mcp_connector_id":"c2"}]"#;
    let e = entries(raw);
    assert_eq!(e.len(), 2);
    assert_eq!(e[1].id, "c2");
    assert!(entries("nope").is_empty());
    let all =
        tools(&json!({"tools": [{"name": "add"}, {"name": "b"}, {"name": "ab"}, {"name": "c"}]}));
    let kept: Vec<String> = select(all.clone(), &e[0])
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(kept, ["add", "b", "ab"]);
    let described = select(all.clone(), &e[0]);
    assert_eq!(described[0].description, "Adds two");
    assert_eq!(described[1].description, HTTP_DESCRIPTION);
    assert_eq!(select(all.clone(), &e[1]).len(), 4);
    let broken = Entry {
        id: "c".into(),
        filters: vec!["(".into()],
        ..Entry::default()
    };
    assert!(select(all, &broken).is_empty());
}
