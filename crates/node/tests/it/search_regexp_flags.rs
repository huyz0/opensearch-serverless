//! docs/specs/regexp-flags: `regexp` `flags` and `max_determinized_states` through HTTP.

use crate::support::{request, start};

fn total(query: &str) -> (u16, String) {
    let node = start();
    let body = format!(r#"{{"query":{query},"size":0}}"#);
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

#[test]
fn an_operator_whose_flag_is_off_is_an_ordinary_character() {
    // `@` is any string under ALL and a literal `@` when the flag is not set.
    for (flags, found) in [
        (r#""flags":"ALL""#, true),
        (r#""flags":"ANYSTRING""#, true),
        (r#""flags":"NONE""#, false),
        (r#""flags":"INTERSECTION|EMPTY""#, false),
        (r#""flags_value":8"#, true),
        (r#""flags_value":0"#, false),
        (r#""flags_value":65535"#, true),
    ] {
        let query = format!(r#"{{"regexp":{{"tag":{{"value":"manu@",{flags}}}}}}}"#);
        let (status, text) = total(&query);
        assert_eq!(status, 200, "{query}: {text}");
        let expect = if found {
            r#""value":1,"relation":"eq""#
        } else {
            r#""value":0,"relation":"eq""#
        };
        assert!(text.contains(expect), "{query}: {text}");
    }
}

#[test]
fn the_determinization_limit_is_read_and_a_bad_flag_is_refused() {
    let (status, text) =
        total(r#"{"regexp":{"tag":{"value":"man.*","max_determinized_states":1}}}"#);
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""value":1,"relation":"eq""#), "{text}");
    for flags in [r#""flags":"BOGUS""#, r#""flags":"COMPLEMENT""#] {
        let (status, text) = total(&format!(
            r#"{{"regexp":{{"tag":{{"value":"man.*",{flags}}}}}}}"#
        ));
        assert_eq!(status, 400, "{flags}: {text}");
    }
}
