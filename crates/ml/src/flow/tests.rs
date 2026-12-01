use super::*;
use serde_json::json;

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

fn strings(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn values_are_text_as_the_agent_carries_them() {
    assert_eq!(text(&json!("a")), "a");
    assert_eq!(text(&json!(3)), "3");
    assert_eq!(text(&json!(true)), "true");
    assert_eq!(
        text(&json!({"q": "a<b>&c='d'"})),
        "{\"q\":\"a\\u003cb\\u003e\\u0026c\\u003d\\u0027d\\u0027\"}"
    );
    assert_eq!(text(&json!([1, "x"])), "[1,\"x\"]");
}

#[test]
fn an_answer_is_escaped_to_sit_inside_a_json_string() {
    assert_eq!(escape("a\"b\nc\\"), "a\\\"b\\nc\\\\");
    assert_eq!(escape(""), "");
}

#[test]
fn a_tool_is_named_by_its_name_or_its_type() {
    assert_eq!(tool_name(&map(json!({"type": "T"}))), "T");
    assert_eq!(tool_name(&map(json!({"type": "T", "name": null}))), "T");
    assert_eq!(tool_name(&map(json!({"type": "T", "name": "n"}))), "n");
    assert_eq!(type_of(&map(json!({}))), "");
}

#[test]
fn parameters_layer_shared_then_own_then_given_then_prefixed() {
    let tool = map(json!({"type": "MLModelTool", "name": "ask",
        "parameters": {"model_id": "m", "keep": "own", "n": 2}}));
    let shared = strings(&[("prev.output", "x"), ("keep", "shared")]);
    let given = strings(&[
        ("question", "q"),
        ("MLModelTool.model_id", "other"),
        ("ask.depth", "3"),
    ]);
    let p = tool_params(&tool, &shared, &given);
    assert_eq!(p["keep"], "own");
    assert_eq!(p["n"], "2");
    assert_eq!(p["prev.output"], "x");
    assert_eq!(p["question"], "q");
    assert_eq!(
        p["model_id"], "other",
        "the type prefix wins over the own value"
    );
    assert_eq!(p["depth"], "3", "the name prefix is stripped too");
}

#[test]
fn an_output_key_and_a_bare_prefix_are_not_stripped() {
    let tool = map(json!({"type": "T"}));
    let given = strings(&[("T.", "bare"), ("T.a.output", "o"), ("T.a", "v")]);
    let p = tool_params(&tool, &BTreeMap::new(), &given);
    assert_eq!(p["a"], "v");
    assert!(!p.contains_key("a.output"));
    assert!(!p.contains_key(""));
}

#[test]
fn the_search_tool_reads_an_index_and_a_query() {
    let (index, body) = search_input(Some(
        r#"{"index":"logs","query":{"query":{"match_all":{}}}}"#,
    ))
    .unwrap();
    assert_eq!(index, "logs");
    assert_eq!(body, json!({"query": {"match_all": {}}}));
    let (_, as_text) = search_input(Some(r#"{"index":"logs","query":"{\"size\":1}"}"#)).unwrap();
    assert_eq!(as_text, json!({"size": 1}));
}

#[test]
fn the_search_tool_refuses_with_stocks_texts() {
    let err = |i: Option<&str>| search_input(i).unwrap_err();
    assert!(err(None).ends_with("Missing: both 'index' and 'query'"));
    assert!(err(Some(r#"{"query":{}}"#)).ends_with("Missing: 'index'"));
    assert!(err(Some(r#"{"index":"a"}"#)).ends_with("Missing: 'query'"));
    assert!(err(Some(r#"{"index":"a","query":null}"#)).ends_with("Missing: 'query'"));
    assert!(err(Some("[1]")).contains("was com.google.gson.JsonArray; at path $"));
    assert!(err(Some("null")).contains("JsonNull"));
    assert!(err(Some("word")).contains("JsonPrimitive"));
    assert!(
        err(Some(r#"{"index":"a","query":"not json"}"#))
            .starts_with("ParsingException[Invalid query format]")
    );
}

#[test]
fn tokens_are_a_quarter_of_the_bytes_rounded_up() {
    assert_eq!(tokens(""), 0);
    assert_eq!(tokens("a"), 1);
    assert_eq!(tokens("abcd"), 1);
    assert_eq!(tokens("abcde"), 2);
}
