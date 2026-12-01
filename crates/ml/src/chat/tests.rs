use super::*;
use serde_json::json;

fn entry(name: &str, schema: Option<&str>) -> ToolEntry {
    ToolEntry {
        name: name.into(),
        description: "d\"q".into(),
        schema: schema.map(Into::into),
        strict: false,
    }
}

#[test]
fn interfaces_are_named_and_others_are_not_served() {
    assert_eq!(Style::of("openai/v1/chat/completions"), Some(Style::OpenAi));
    assert_eq!(Style::of("bedrock/converse/claude"), Some(Style::Bedrock));
    assert_eq!(
        Style::of("gemini/v1beta/generatecontent"),
        Some(Style::Gemini)
    );
    assert_eq!(Style::of("bedrock/converse/deepseek_r1"), None);
    assert!(UNSUPPORTED.contains("openai/v1/chat/completions"));
}

#[test]
fn an_openai_answer_is_words_or_its_first_tool_call() {
    let words = json!({"choices": [{"message": {"content": "hi"}}]});
    assert_eq!(parse(Style::OpenAi, &words), Ok(Reply::Text("hi".into())));
    let message = json!({"role": "assistant", "tool_calls": [
        {"id": "c1", "function": {"name": "t", "arguments": "{\"a\":1}"}}]});
    let call = json!({"choices": [{"message": message}]});
    let Ok(Reply::Tool(t)) = parse(Style::OpenAi, &call) else {
        panic!("a tool call");
    };
    assert_eq!((t.id.as_str(), t.name.as_str()), ("c1", "t"));
    assert_eq!(t.arguments, "{\"a\":1}");
    assert_eq!(t.message, message);
    assert_eq!(
        parse(Style::OpenAi, &json!({})),
        Err("Missing property in path $['choices']".into())
    );
    assert!(parse(Style::OpenAi, &json!({"choices": [{"message": {}}]})).is_err());
}

#[test]
fn a_bedrock_answer_reads_the_tool_use_only_when_it_stopped_for_one() {
    let message = json!({"content": [{"text": "x"},
        {"toolUse": {"toolUseId": "u1", "name": "t", "input": {"k": 1}}},
        {"toolUse": {"toolUseId": "u2", "name": "t2", "input": {}}}]});
    let data = json!({"output": {"message": message}, "stopReason": "tool_use"});
    let Ok(Reply::Tool(t)) = parse(Style::Bedrock, &data) else {
        panic!("a tool call");
    };
    assert_eq!((t.id.as_str(), t.arguments.as_str()), ("u1", "{\"k\":1}"));
    assert_eq!(t.message["content"].as_array().map(Vec::len), Some(2));
    let done = json!({"output": {"message": message}, "stopReason": "end_turn"});
    assert_eq!(parse(Style::Bedrock, &done), Ok(Reply::Text("x".into())));
    assert_eq!(
        parse(Style::Bedrock, &json!({"output": 1})),
        Err("Missing property in path $['output']".into())
    );
}

#[test]
fn a_gemini_answer_is_text_in_the_first_part_or_a_function_call() {
    let text = json!({"candidates": [{"content": {"parts": [{"text": "yo"}]}}]});
    assert_eq!(parse(Style::Gemini, &text), Ok(Reply::Text("yo".into())));
    let call = json!({"candidates": [{"content": {"parts": [
        {"functionCall": {"name": "t", "args": {"a": 2}}},
        {"functionCall": {"name": "u", "args": {}}}]}}]});
    let Ok(Reply::Tool(t)) = parse(Style::Gemini, &call) else {
        panic!("a tool call");
    };
    assert_eq!((t.id.as_str(), t.name.as_str()), ("t", "t"));
    assert_eq!(t.arguments, "{\"a\":2}");
    assert_eq!(t.message["parts"].as_array().map(Vec::len), Some(1));
    let none = json!({"candidates": [{"content": {"parts": [{}]}}]});
    assert!(parse(Style::Gemini, &none).is_err());
    assert_eq!(
        parse(Style::Gemini, &json!({})),
        Err("Missing property in path $['candidates']".into())
    );
}

#[test]
fn history_and_results_are_json_the_prompt_can_carry() {
    for style in [Style::OpenAi, Style::Bedrock, Style::Gemini] {
        let turn = format!("[{}null]", history_turn(style, "q\"1", "a\n2"));
        assert!(serde_json::from_str::<Value>(&turn).is_ok(), "{turn}");
        for error in [false, true] {
            let r = tool_result(style, "i\"d", "n", "out\n", error);
            assert!(serde_json::from_str::<Value>(&r).is_ok(), "{r}");
        }
    }
    let ok = tool_result(Style::OpenAi, "i", "n", "o", false);
    assert!(ok.starts_with("{\"tool_call_id\""));
    let bad = tool_result(Style::OpenAi, "i", "n", "o", true);
    assert!(bad.starts_with("{\"role\":\"tool\""));
    assert!(tool_result(Style::Bedrock, "i", "n", "o", false).contains("\"status\":null"));
}

#[test]
fn tools_are_listed_in_each_interfaces_form() {
    let tools = [entry(
        "a",
        Some("{\"type\":\"object\",\"additionalProperties\":false}"),
    )];
    let open = tool_configs(Style::OpenAi, &tools);
    assert!(open.starts_with(", \"tools\": [{\"type\": \"function\""));
    assert!(open.ends_with("\"parallel_tool_calls\": false"));
    assert!(open.contains("\"description\": \"d\\\"q\""));
    let bed = tool_configs(Style::Bedrock, &tools);
    assert!(bed.starts_with(", \"toolConfig\": {\"tools\": [{\"toolSpec\""));
    let gem = tool_configs(Style::Gemini, &tools);
    assert!(gem.contains("\"parameters\":{\"type\":\"object\"}"));
    assert!(gem.contains("\"mode\": \"AUTO\""));
    let bare = [entry("b", None)];
    assert!(tool_configs(Style::OpenAi, &bare).contains("${tool.attributes.input_schema}"));
    assert!(tool_configs(Style::Gemini, &bare).contains("input_schema_cleaned"));
    let broken = [entry("c", Some("not json"))];
    assert!(tool_configs(Style::Gemini, &broken).contains("\"parameters\":not json"));
}
