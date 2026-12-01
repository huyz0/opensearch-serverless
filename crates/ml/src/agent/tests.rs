use super::*;
use serde_json::json;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

fn bad_text(v: Value) -> String {
    match parse(&obj(v)) {
        Err(AgentError::Bad(t)) => t,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_flow_agent_registers_as_the_stock_recording_shows() {
    let agent = parse(&obj(
        json!({"name": "compat-a1", "type": "flow", "description": "d",
        "tools": [{"type": "MLModelTool", "parameters": {"model_id": "nope"}}]}),
    ))
    .unwrap();
    assert_eq!(
        Value::Object(agent),
        json!({"name": "compat-a1", "type": "flow", "description": "d",
            "tools": [{"type": "MLModelTool", "parameters": {"model_id": "nope"},
                       "include_output_in_agent_response": false}]})
    );
    let bare = parse(&obj(json!({"name": "a", "type": "flow"}))).unwrap();
    assert_eq!(Value::Object(bare), json!({"name": "a", "type": "flow"}));
}

#[test]
fn each_refusal_says_what_stock_says() {
    assert_eq!(
        bad_text(json!({"type": "flow"})),
        "Agent name can't be null"
    );
    assert_eq!(bad_text(json!({"name": "a"})), "Agent type can't be null");
    assert_eq!(
        bad_text(json!({"name": "a", "type": "nope"})),
        "Invalid Agent Type"
    );
    assert_eq!(
        bad_text(json!({"name": " ", "type": "flow"})),
        "Agent name cannot be empty or exceed max length of 128 characters"
    );
    let long = "x".repeat(129);
    assert!(bad_text(json!({"name": long, "type": "flow"})).contains("128"));
    let exactly = "x".repeat(128);
    assert!(parse(&obj(json!({"name": exactly, "type": "flow"}))).is_ok());
    assert_eq!(
        bad_text(json!({"name": "a", "type": "conversational"})),
        "We need model information for the conversational agent type"
    );
    assert!(
        parse(&obj(
            json!({"name": "a", "type": "CONVERSATIONAL", "llm": {"model_id": "m"}})
        ))
        .is_ok()
    );
    assert_eq!(
        bad_text(json!({"name": "a", "type": "flow", "llm": {}})),
        "model id is null"
    );
    assert_eq!(
        bad_text(json!({"name": "a", "type": "flow", "model": {}})),
        "model_provider must be provided"
    );
    assert_eq!(
        bad_text(json!({"name": "a", "type": "flow", "tools": [{}]})),
        "tool type is null"
    );
    assert_eq!(
        bad_text(json!({"name": "a", "type": "flow", "tools": [{"type": "T"}, {"type": "T"}]})),
        "Duplicate tool defined in agent configuration"
    );
    assert!(
        parse(&obj(json!({"name": "a", "type": "flow",
        "tools": [{"type": "T"}, {"type": "T", "name": "other"}]})))
        .is_ok()
    );
    assert_eq!(
        bad_text(json!({"name": "a", "type": "flow", "tools": "x"})),
        "Failed to parse object: expecting token of type [START_ARRAY] but found [VALUE_STRING]"
    );
    assert!(bad_text(json!({"name": "a", "type": "flow", "llm": 3})).contains("[VALUE_NUMBER]"));
    assert!(
        bad_text(json!({"name": "a", "type": "flow", "memory": true})).contains("[VALUE_TRUE]")
    );
    assert!(
        bad_text(json!({"name": "a", "type": "flow", "memory": false})).contains("[VALUE_FALSE]")
    );
    assert!(bad_text(json!({"name": "a", "type": "flow", "llm": []})).contains("[START_ARRAY]"));
    assert!(bad_text(json!({"name": "a", "type": "flow", "tools": {}})).contains("[START_OBJECT]"));
    assert!(bad_text(json!({"name": ["a"], "type": "flow"})).contains("START_ARRAY"));
    assert!(bad_text(json!({"name": null, "type": "flow"})).contains("VALUE_NULL"));
    assert!(bad_text(json!({"name": "a", "type": {}})).contains("START_OBJECT"));
}

#[test]
fn v2_and_planner_agents_have_their_own_requirements() {
    let v2 = |m: Value| bad_text(json!({"name": "a", "type": "conversational_v2", "memory": m}));
    assert!(v2(json!({"type": "conversation_index"})).starts_with("V2 agents"));
    assert!(bad_text(json!({"name": "a", "type": "conversational_v2"})).starts_with("V2 agents"));
    assert!(
        parse(&obj(json!({"name": "a", "type": "conversational_v2",
        "memory": {"type": "agentic_memory"}})))
        .is_ok()
    );
    assert!(
        parse(&obj(json!({"name": "a", "type": "conversational_v2",
        "memory": {"type": "remote_agentic_memory"}})))
        .is_ok()
    );
    match parse(&obj(
        json!({"name": "a", "type": "plan_execute_and_reflect"}),
    )) {
        Err(AgentError::Server(t)) => assert!(t.contains("getParameters()")),
        other => panic!("{other:?}"),
    }
    let planner = parse(&obj(
        json!({"name": "p", "type": "plan_execute_and_reflect",
        "llm": {"model_id": "m"}, "parameters": {"k": 3, "j": true}}),
    ))
    .unwrap();
    assert!(is_planner(&planner));
    assert_eq!(planner["parameters"], json!({"k": "3", "j": "true"}));
    let executor = executor_of(&planner);
    assert_eq!(executor["name"], "p (ReAct)");
    assert_eq!(executor["type"], "CONVERSATIONAL");
    assert_eq!(
        executor["description"],
        "Execution Agent for Plan Execute Reflect - p"
    );
    assert_eq!(executor["llm"], planner["llm"]);
    assert!(!is_planner(&executor));
}

#[test]
fn text_parameters_memory_and_the_tool_fields_are_shaped_as_stock_shapes_them() {
    let agent = parse(&obj(json!({"name": "a", "type": "flow", "app_type": 7,
        "memory": {"type": "conversation_index", "session_id": "s", "window_size": "5"},
        "llm": {"model_id": "m", "parameters": {"n": {"x": 1}, "t": "text", "z": null}},
        "tools": [{"type": "T", "name": "n", "description": "d", "attributes": {"a": 1},
                   "parameters": {"p": [1]}, "config": {"c": true},
                   "include_output_in_agent_response": true}]})))
    .unwrap();
    assert_eq!(agent["app_type"], "7");
    assert_eq!(
        agent["memory"],
        json!({"type": "conversation_index", "session_id": "s", "window_size": 5})
    );
    assert_eq!(
        agent["llm"]["parameters"],
        json!({"n": "{\"x\":1}", "t": "text", "z": null})
    );
    assert_eq!(
        agent["tools"][0],
        json!({"type": "T", "name": "n", "description": "d", "attributes": {"a": "1"},
               "parameters": {"p": "[1]"}, "config": {"c": "true"},
               "include_output_in_agent_response": true})
    );
    let w = parse(&obj(
        json!({"name": "a", "type": "flow", "memory": {"window_size": 4.0}}),
    ))
    .unwrap();
    assert_eq!(w["memory"]["window_size"], 4);
    let w = parse(&obj(
        json!({"name": "a", "type": "flow", "memory": {"window_size": "x"}}),
    ))
    .unwrap();
    assert_eq!(w["memory"], json!({}));
    let w = parse(&obj(
        json!({"name": "a", "type": "flow", "memory": {"window_size": []}}),
    ))
    .unwrap();
    assert_eq!(w["memory"], json!({}));
}

fn stored() -> Map<String, Value> {
    obj(
        json!({"name": "a", "type": "flow", "llm": {"model_id": "m", "parameters": {"a": "1"}},
        "parameters": {"p": "1"}, "memory": {"type": "conversation_index", "session_id": "s"}}),
    )
}

#[test]
fn an_update_merges_what_it_names_and_keeps_the_rest() {
    let fields = update_fields(
        &stored(),
        &obj(
            json!({"name": "b", "description": "new", "app_type": "x", "type": "flow",
            "llm": {"model_id": "m2", "parameters": {"b": 2}},
            "parameters": {"q": "2"}, "tools": [{"type": "T"}],
            "memory": {"window_size": 3}}),
        ),
    )
    .unwrap();
    assert_eq!(fields["name"], "b");
    assert_eq!(fields["description"], "new");
    assert_eq!(fields["app_type"], "x");
    assert_eq!(
        fields["llm"],
        json!({"model_id": "m2", "parameters": {"a": "1", "b": "2"}})
    );
    assert_eq!(fields["parameters"], json!({"p": "1", "q": "2"}));
    assert_eq!(fields["tools"][0]["type"], "T");
    assert_eq!(
        fields["memory"],
        json!({"type": "conversation_index", "session_id": "s", "window_size": 3})
    );
    let none = update_fields(&stored(), &Map::new()).unwrap();
    assert!(none.is_empty());
    let empty_tools = update_fields(&stored(), &obj(json!({"tools": []}))).unwrap();
    assert!(!empty_tools.contains_key("tools"));
    let llm_only = update_fields(&stored(), &obj(json!({"llm": {}}))).unwrap();
    assert_eq!(llm_only["llm"], stored()["llm"]);
    let fresh = update_fields(
        &obj(json!({"type": "flow"})),
        &obj(json!({"llm": {"model_id": "z"}})),
    )
    .unwrap();
    assert_eq!(fresh["llm"], json!({"model_id": "z"}));
}

#[test]
fn an_update_refuses_what_stock_refuses() {
    let refused = |body: Value| match update_fields(&stored(), &obj(body)) {
        Err(e) => e,
        Ok(f) => panic!("{f:?}"),
    };
    assert_eq!(
        refused(json!({"type": "conversational"})),
        AgentError::Bad("Agent type cannot be updated".into())
    );
    assert!(matches!(refused(json!({"name": ""})), AgentError::Bad(t) if t.contains("128")));
    assert!(matches!(
        refused(json!({"name": "x".repeat(129)})),
        AgentError::Bad(_)
    ));
    assert_eq!(
        refused(json!({"memory": {"type": "other"}})),
        AgentError::Bad("Invalid memory type: other".into())
    );
    match update_fields(
        &obj(json!({"type": "flow"})),
        &obj(json!({"memory": {"window_size": 1}})),
    ) {
        Err(AgentError::Server(t)) => assert!(t.contains("originalMemory")),
        other => panic!("{other:?}"),
    }
    assert!(update_fields(&stored(), &obj(json!({"name": "x".repeat(128)}))).is_ok());
}
