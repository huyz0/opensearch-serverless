use super::*;

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

fn none(_: &str) -> bool {
    false
}

#[test]
fn index_bodies_are_one_shard_with_their_mappings() {
    for body in [container_index(), working_index(), sessions_index()] {
        assert_eq!(body["settings"]["index.number_of_shards"], 1);
        assert!(body["mappings"]["properties"].is_object());
        assert!(!body.to_string().contains("flat_object"));
    }
    assert_eq!(
        working_index()["mappings"]["properties"]["namespace"]["type"],
        "object"
    );
}

#[test]
fn an_index_is_named_by_prefix_system_flag_and_type() {
    let cfg = map(json!({"index_prefix": "p"}));
    assert_eq!(
        index_name(&cfg, "working"),
        ".plugins-ml-am-p-memory-working"
    );
    let user = map(json!({"index_prefix": "p", "use_system_index": false}));
    assert_eq!(index_name(&user, "sessions"), "p-memory-sessions");
    assert_eq!(
        index_name(&Map::new(), "working"),
        ".plugins-ml-am-default-memory-working"
    );
    assert!(check_type("working").is_ok());
    assert_eq!(
        check_type("x").unwrap_err().reason,
        "Invalid memory type: x. Must be one of: sessions, working, long-term, history"
    );
}

#[test]
fn a_container_is_stored_with_its_defaults() {
    let body = map(
        json!({"name": "n", "description": "d", "backend_roles": ["r"],
        "configuration": {"max_infer_size": 3, "disable_session": true}}),
    );
    let doc = new_container(&body, 7, &mut none).unwrap();
    assert_eq!(doc["name"], "n");
    assert_eq!(doc["created_time"], 7);
    assert_eq!(doc["backend_roles"], json!(["r"]));
    let c = &doc["configuration"];
    assert_eq!(c["index_prefix"], "default");
    assert_eq!(c["max_infer_size"], 3);
    assert_eq!(c["disable_session"], true);
    assert_eq!(c["disable_history"], false);
    assert_eq!(c["use_system_index"], true);
}

#[test]
fn a_container_stock_refuses_is_refused_with_its_text() {
    let refuse = |v: Value| new_container(&map(v), 0, &mut none).unwrap_err();
    assert_eq!(refuse(json!({})).reason, "name is null");
    let bad = refuse(json!({"name": "n", "configuration": {"index_prefix": "a b"}}));
    assert_eq!((bad.kind, bad.status), ("parse_exception", 400));
    assert!(
        bad.reason
            .starts_with("missing or invalid index prefix [a b]")
    );
    assert_eq!(
        refuse(json!({"name": "n", "configuration": {"max_infer_size": 11}})).reason,
        "Maximum infer size cannot exceed 10"
    );
    assert_eq!(
        refuse(json!({"name": "n", "configuration": {"embedding_model_type": "TEXT_EMBEDDING"}}))
            .reason,
        "Dimension is required for TEXT_EMBEDDING"
    );
    let strategies =
        refuse(json!({"name": "n", "configuration": {"strategies": [{"type": "SEMANTIC"}]}}));
    assert!(
        strategies
            .reason
            .contains("Missing: LLM model and embedding model.")
    );
    let kind = refuse(json!({"name": "n", "configuration": {"strategies": [{"type": "x"}]}}));
    assert_eq!(
        kind.reason,
        "Invalid memory type: x. Must be SEMANTIC, USER_PREFERENCE, or SUMMARY"
    );
    let llm = refuse(json!({"name": "n", "configuration": {"llm_id": "m"}}));
    assert_eq!(llm.reason, "LLM model with ID m not found");
    let emb = refuse(json!({"name": "n", "configuration": {"embedding_model_id": "e"}}));
    assert_eq!(emb.reason, "Embedding model with ID e not found");
    let served = new_container(
        &map(json!({"name": "n", "configuration": {"llm_id": "m"}})),
        0,
        &mut |_| true,
    )
    .unwrap_err();
    assert_eq!(served.status, 501);
}

#[test]
fn a_container_update_sets_what_it_names_and_refuses_retention_and_bare_strategies() {
    let current = map(json!({"configuration": {"llm_id": "m"}}));
    let fields = container_update(
        &current,
        &map(json!({"name": "x", "backend_roles": ["a"]})),
        9,
    )
    .unwrap();
    assert_eq!(fields["name"], "x");
    assert_eq!(fields["last_updated_time"], 9);
    let retention = container_update(
        &current,
        &map(json!({"configuration": {"retention_policy": {}}})),
        0,
    )
    .unwrap_err();
    assert_eq!(retention.status, 403);
    let no_ns = container_update(
        &current,
        &map(json!({"configuration": {"strategies": [{"type": "SUMMARY"}]}})),
        0,
    )
    .unwrap_err();
    assert!(no_ns.reason.starts_with("Strategy namespace is required"));
    let models = container_update(
        &Map::new(),
        &map(json!({"configuration": {"strategies": [{"namespace": ["a"]}]}})),
        0,
    )
    .unwrap_err();
    assert!(models.reason.starts_with("Strategies require both"));
    let with_llm =
        container_update(&current, &map(json!({"configuration": {"llm_id": "n"}})), 0).unwrap();
    assert_eq!(with_llm["configuration"]["max_infer_size"], 5);
}

#[test]
fn a_working_memory_keeps_its_namespace_session_and_messages() {
    let body = map(
        json!({"messages": [{"role": "user", "content": [{"text": "hi", "type": "text"}]}],
        "namespace": {"session_id": "s1", "n": 3, "o": {"a": 1}, "z": null},
        "tags": {"t": true}, "structured_data": {"k": 1}, "payload_type": "DATA",
        "binary_data": "b", "message_id": 4, "checkpoint_id": "c", "infer": false}),
    );
    let w = new_working(&body, 5).unwrap();
    assert!(!w.infer);
    let d = &w.doc;
    assert_eq!(d["payload_type"], "data");
    assert_eq!(d["session_id"], "s1");
    assert_eq!(d["namespace_size"], 3);
    assert_eq!(d["namespace"]["n"], "3");
    assert_eq!(d["namespace"]["o"], "{\"a\":1}");
    assert_eq!(d["tags"]["t"], "true");
    assert_eq!(d["messages"][0]["role"], "user");
    assert_eq!(d["message_id"], 4);
    let plain = new_working(&Map::new(), 1).unwrap().doc;
    assert_eq!(plain["payload_type"], "conversational");
    assert!(!plain.contains_key("namespace"));
}

#[test]
fn a_working_memory_stock_refuses_is_refused_with_its_text() {
    let refuse = |v: Value| new_working(&map(v), 0).unwrap_err().reason;
    assert_eq!(
        refuse(json!({"messages": [{"role": "u"}]})),
        "Message must have role and content"
    );
    assert_eq!(
        refuse(json!({"messages": [1]})),
        "Message must have role and content"
    );
    assert_eq!(
        refuse(json!({"payload_type": "x"})),
        "Invalid working memory type: x. Must be one of: CONVERSATIONAL, DATA"
    );
    let odd = new_working(&map(json!({"structured_data": 5})), 0)
        .unwrap()
        .doc;
    assert_eq!(odd["structured_data"], json!({}));
}

#[test]
fn a_memory_reads_back_its_types_fields_and_updates_its_types_fields() {
    let stored = map(
        json!({"memory_container_id": "c", "summary": "s", "extra": 1,
        "messages": [{"role": "u", "content": []}]}),
    );
    let session = memory_view("sessions", &stored).unwrap();
    assert_eq!(session, json!({"memory_container_id": "c", "summary": "s"}));
    let working = memory_view("working", &stored).unwrap();
    assert!(working.get("extra").is_none() && working["messages"].is_array());
    let other = memory_view("long-term", &stored).unwrap();
    assert_eq!(other["extra"], 1);
    let broken = map(json!({"messages": [{"role": "u"}]}));
    assert!(memory_view("working", &broken).is_err());
    assert!(memory_update("working", &Map::new(), 0).is_err());
    let w = memory_update(
        "working",
        &map(json!({"tags": {"a": "b"}, "summary": "no"})),
        3,
    )
    .unwrap();
    assert!(w.contains_key("tags") && !w.contains_key("summary"));
    let s = memory_update("sessions", &map(json!({"summary": "yes", "tags": 1})), 3).unwrap();
    assert!(s.contains_key("summary") && !s.contains_key("tags"));
    assert_eq!(
        new_session("c", &json!({"a": "b"}), 2)["memory_container_id"],
        "c"
    );
    assert_eq!(
        container_view(&map(json!({"name": "n", "owner": 1, "tenant_id": "t"}))),
        json!({"name": "n"})
    );
}
