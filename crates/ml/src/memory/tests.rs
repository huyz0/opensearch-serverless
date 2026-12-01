use super::*;
use serde_json::json;

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

const NOW: &str = "2026-12-01T00:00:00Z";

#[test]
fn a_memory_is_written_with_its_times_then_what_was_given() {
    let doc = new_memory(
        &obj(json!({"name": "n", "application_type": "chat", "additional_info": {"k": "v"}})),
        NOW,
    )
    .unwrap();
    assert_eq!(
        Value::Object(doc.clone()),
        json!({"updated_time": NOW, "create_time": NOW, "application_type": "chat",
               "additional_info": {"k": "v"}, "name": "n"})
    );
    let bare = new_memory(&Map::new(), NOW).unwrap();
    assert_eq!(bare.len(), 2);
}

#[test]
fn a_memory_field_of_the_wrong_type_is_stocks_cast_failure() {
    let err = new_memory(&obj(json!({"name": {"a": 1}})), NOW).unwrap_err();
    assert!(
        err.0
            .starts_with("class java.util.HashMap cannot be cast to class java.lang.String"),
        "{err:?}"
    );
    let err = new_memory(&obj(json!({"additional_info": "x"})), NOW).unwrap_err();
    assert!(
        err.0
            .contains("java.lang.String cannot be cast to class java.util.Map"),
        "{err:?}"
    );
    assert!(new_memory(&obj(json!({"name": 5})), NOW).is_err());
    assert!(
        new_memory(&obj(json!({"name": true})), NOW)
            .unwrap_err()
            .0
            .contains("java.lang.Boolean")
    );
}

#[test]
fn a_memory_reads_back_in_stocks_order_and_an_update_merges_its_info() {
    let doc = obj(json!({"updated_time": "u", "create_time": "c", "name": "n",
        "additional_info": {"a": "1"}, "user": "me"}));
    let view = memory_view("m1", &doc);
    assert_eq!(view.as_object().unwrap().len(), 6);
    let fields = memory_update(
        &doc,
        &obj(json!({"name": "m", "additional_info": {"b": "2"}})),
        NOW,
    );
    assert_eq!(
        Value::Object(fields),
        json!({"name": "m", "additional_info": {"a": "1", "b": "2"}, "updated_time": NOW})
    );
    let only_time = memory_update(&doc, &Map::new(), NOW);
    assert_eq!(Value::Object(only_time), json!({"updated_time": NOW}));
    assert_eq!(memory_view("x", &Map::new())["name"], Value::Null);
}

#[test]
fn a_message_is_written_with_every_field() {
    let m = new_message(
        "m1",
        &obj(
            json!({"input": "hi", "response": "yo", "prompt_template": "t", "origin": "o",
            "additional_info": {"k": 3}}),
        ),
        NOW,
    )
    .unwrap();
    assert_eq!(
        m.len(),
        10,
        "every field is written, the absent ones as null"
    );
    assert_eq!(
        m["additional_info"],
        json!({"k": "3"}),
        "values are read as text"
    );
    assert_eq!(m["trace_number"], Value::Null);
    assert_eq!(m["parent_message_id"], Value::Null);
}

#[test]
fn a_trace_names_its_parent_and_a_message_that_is_not_one_does_not() {
    let trace = new_message(
        "m",
        &obj(json!({"input": "i", "trace_number": 2, "parent_message_id": "p"})),
        NOW,
    )
    .unwrap();
    assert_eq!(trace["trace_number"], 2);
    assert_eq!(trace["parent_message_id"], "p");
    let plain = new_message(
        "m",
        &obj(json!({"input": "i", "parent_message_id": "p"})),
        NOW,
    )
    .unwrap();
    assert_eq!(
        plain["parent_message_id"],
        Value::Null,
        "a parent means nothing without a trace number"
    );
    let float = new_message("m", &obj(json!({"input": "i", "trace_number": 3.0})), NOW).unwrap();
    assert_eq!(float["trace_number"], 3);
    let wrapped = new_message(
        "m",
        &obj(json!({"input": "i", "trace_number": 4_294_967_297_i64})),
        NOW,
    )
    .unwrap();
    assert_eq!(wrapped["trace_number"], 1, "the low 32 bits, as intValue");
}

#[test]
fn a_message_stock_refuses_is_refused_with_its_text() {
    let text = |v: Value| new_message("m", &obj(v), NOW).unwrap_err().0;
    assert_eq!(
        text(json!({})),
        "At least one of the following parameters must be non-empty: input, prompt_template, response, origin, additional_info"
    );
    assert!(text(json!({"input": "", "additional_info": {}})).starts_with("At least one"));
    assert_eq!(
        text(json!({"input": {"a": 1}})),
        "Can't get text on a START_OBJECT at 1:1"
    );
    assert_eq!(
        text(json!({"input": "i", "additional_info": {"a": [1]}})),
        "Can't get text on a START_OBJECT at 1:1"
    );
    assert_eq!(
        text(json!({"input": "i", "trace_number": "1"})),
        "Integer value passed as String"
    );
    assert_eq!(
        text(json!({"input": "i", "trace_number": 1.5})),
        "1.5 cannot be converted to Integer without data loss"
    );
    assert!(text(json!({"input": "i", "trace_number": 3.0e10})).ends_with("without data loss"));
    assert!(new_message("m", &obj(json!({"response": "r"})), NOW).is_ok());
    assert!(new_message("m", &obj(json!({"origin": "o"})), NOW).is_ok());
    assert!(new_message("m", &obj(json!({"prompt_template": "t"})), NOW).is_ok());
    assert!(new_message("m", &obj(json!({"additional_info": {"a": "b"}})), NOW).is_ok());
}

#[test]
fn a_message_reads_back_and_a_trace_shows_its_steps() {
    let doc = obj(
        json!({"memory_id": "m", "create_time": "c", "updated_time": "u", "input": "i",
        "trace_number": 1, "parent_message_id": "p"}),
    );
    let turn = message_view("a", &doc, false);
    assert!(turn.get("trace_number").is_none() && turn.get("parent_message_id").is_none());
    let step = message_view("a", &doc, true);
    assert_eq!(step["trace_number"], 1);
    assert_eq!(step["parent_message_id"], "p");
    assert_eq!(step["message_id"], "a");
    let fields = message_update(
        &doc,
        &obj(json!({"response": "r", "additional_info": {"k": "v"}, "input": "ignored"})),
        NOW,
    );
    assert_eq!(
        Value::Object(fields),
        json!({"response": "r", "additional_info": {"k": "v"}, "updated_time": NOW})
    );
}

#[test]
fn paging_reads_its_numbers_and_refuses_what_stock_does() {
    assert_eq!(paging(None, None, "interactions").unwrap(), (10, 0));
    assert_eq!(paging(Some("5"), Some("20"), "traces").unwrap(), (5, 20));
    assert_eq!(paging(Some("1000"), None, "traces").unwrap().0, 1000);
    assert_eq!(
        paging(Some("0"), None, "conversations").unwrap_err().0,
        "Can't list 0 or negative conversations"
    );
    assert_eq!(
        paging(Some("-1"), None, "interactions").unwrap_err().0,
        "The number of interactions to retrieve must be positive"
    );
    assert_eq!(
        paging(None, Some("-1"), "traces").unwrap_err().0,
        "The starting position must be nonnegative"
    );
    assert_eq!(
        paging(Some("x"), None, "traces").unwrap_err().0,
        "For input string: \"x\""
    );
    assert_eq!(
        paging(Some("1001"), None, "traces").unwrap_err().0,
        "max_results can be at most 1000"
    );
}

#[test]
fn a_full_page_names_where_the_next_begins() {
    let two = vec![json!(1), json!(2)];
    assert_eq!(
        page("memories", two.clone(), 2, 4),
        json!({"memories": [1, 2], "next_token": 6})
    );
    assert_eq!(page("memories", two, 3, 4), json!({"memories": [1, 2]}));
    assert_eq!(page("memories", vec![], 3, 0), json!({"memories": []}));
}
