use super::{cluster, json, json_of};

#[test]
fn core_options_term_vector_filter() {
    let cluster = cluster();
    let call =
        |method: &str, target: &str, body: Option<&str>| cluster.call(0, method, target, body);
    for path in [
        "/docs/_termvectors/a?fields=t",
        "/docs/_termvectors/a?term_statistics=true",
        "/docs/_termvectors/a?fields=t&term_statistics=true&field_statistics=false",
    ] {
        let refused = call("POST", path, Some(r#"{"filter":{}}"#));
        assert_eq!(refused.status, 400, "{path} {}", refused.text());
        assert!(refused.text().contains("[filter] requires"));
    }
    let artificial = call(
        "POST",
        "/docs/_termvectors?fields=t&term_statistics=true",
        Some(r#"{"doc":{"t":"a"},"filter":{}}"#),
    );
    assert_eq!(artificial.status, 400);
    let filtered = call(
        "POST",
        "/docs/_termvectors/a?fields=t&term_statistics=true",
        Some(r#"{"filter":{"min_term_freq":2,"max_num_terms":1}}"#),
    );
    assert_eq!(filtered.status, 200, "{}", filtered.text());
    let answer = json_of(&filtered.text());
    let selected = &answer["term_vectors"]["t"]["terms"];
    assert_eq!(selected.as_object().unwrap().len(), 1);
    let docs = answer["term_vectors"]["t"]["field_statistics"]["doc_count"]
        .as_f64()
        .unwrap();
    let score = 2.0 * (1.0 + ((docs + 1.0) / 2.0).ln());
    assert!((selected["the"]["score"].as_f64().unwrap() - score).abs() < 0.000001);
    let best = call(
        "POST",
        "/docs/_termvectors/a?fields=t&term_statistics=true",
        Some(r#"{"filter":{"max_num_terms":1}}"#),
    );
    assert_eq!(
        &json_of(&best.text())["term_vectors"]["t"]["terms"],
        selected
    );
    for filter in [
        r#"{"max_term_freq":1,"max_doc_freq":0}"#,
        r#"{"min_doc_freq":4}"#,
        r#"{"min_term_freq":3}"#,
    ] {
        let reply = call(
            "POST",
            "/docs/_termvectors/a?fields=t&term_statistics=true",
            Some(&format!(r#"{{"filter":{filter}}}"#)),
        );
        assert_eq!(
            json_of(&reply.text())["term_vectors"]["t"]["terms"],
            json!({})
        );
    }
    let multi = call(
        "POST",
        "/docs/_mtermvectors",
        Some(
            r#"{"docs":[{"_id":"a","filter":{}},{"_id":"a","term_statistics":true,"fields":["t"],"filter":{"max_term_freq":1}}]}"#,
        ),
    );
    let docs = json_of(&multi.text());
    assert!(docs["docs"][0]["error"].is_object(), "{docs}");
    let terms = &docs["docs"][1]["term_vectors"]["t"]["terms"];
    assert_eq!(terms.as_object().unwrap().len(), 3);
    assert!(terms.get("the").is_none());
}
