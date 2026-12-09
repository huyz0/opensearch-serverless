use super::*;

// docs/specs/nodes-info-sections AC-1, AC-2, AC-3
#[test]
fn the_asking_node_draws_os_and_process_and_a_peer_does_not() {
    let r = two_nodes();
    let v = json(&r, "/_nodes");
    let n1 = &v["nodes"]["n1"];
    assert!(n1["os"]["available_processors"].as_u64().unwrap() >= 1);
    assert_eq!(
        n1["os"]["available_processors"],
        n1["os"]["allocated_processors"]
    );
    assert_eq!(n1["os"]["refresh_interval_in_millis"], 1000);
    assert_eq!(n1["process"]["id"], u64::from(std::process::id()));
    assert_eq!(n1["process"]["mlockall"], false);
    assert_eq!(
        n1["plugins"],
        serde_json::json!([]),
        "no plugin is mounted here"
    );
    let n2 = &v["nodes"]["n2"];
    for section in ["os", "process", "plugins"] {
        assert!(n2.get(section).is_none(), "{section}: {n2}");
    }
}

// docs/specs/nodes-info-sections AC-4
#[test]
fn a_metric_path_draws_only_the_sections_it_names() {
    let r = two_nodes();
    let os = json(&r, "/_nodes/os");
    assert!(os["nodes"]["n1"]["os"].is_object());
    for other in ["process", "plugins", "http", "transport"] {
        assert!(os["nodes"]["n1"].get(other).is_none(), "{other}");
    }
    let both = json(&r, "/_nodes/_local/process,plugins");
    assert!(both["nodes"]["n1"]["process"].is_object());
    assert!(both["nodes"]["n1"]["plugins"].is_array());
    assert!(both["nodes"]["n1"].get("os").is_none());
}
