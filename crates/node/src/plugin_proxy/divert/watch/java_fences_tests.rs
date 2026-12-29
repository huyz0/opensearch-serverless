use super::*;

#[test]
fn only_templates_named_for_a_release_fencing_one_name_are_read() {
    let body = br#"{"index_templates":[
      {"name":"oss-release-logs-r1","index_template":{"index_patterns":["logs"],
        "_meta":{"release":"R1","uuid":"U1"}}},
      {"name":"oss-release-two","index_template":{"index_patterns":["a","b"],
        "_meta":{"release":"R2","uuid":"U2"}}},
      {"name":"oss-release-bare","index_template":{"index_patterns":["c"]}},
      {"name":"mine","index_template":{"index_patterns":["d"],
        "_meta":{"release":"R3","uuid":"U3"}}}
    ]}"#;
    assert_eq!(
        read(body).expect("reads"),
        vec![Fence {
            template: "oss-release-logs-r1".to_owned(),
            name: "logs".to_owned(),
            release: "R1".to_owned(),
            uuid: "U1".to_owned(),
        }]
    );
    assert_eq!(read(br#"{"index_templates":[]}"#).expect("reads"), vec![]);
    assert!(read(b"{}").is_err());
    assert!(read(b"[").is_err());
}
