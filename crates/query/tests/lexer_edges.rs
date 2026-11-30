//! The lexer's bounds at their exact edge, what is a comment and what is an operator,
//! and where a `.` starts a name; with the `LIKE` matcher's ends and `describe_many`'s
//! column filter.

use oss_query::{Limits, Mapping, describe_many, like, parse};
use serde_json::json;

fn limits(f: impl FnOnce(&mut Limits)) -> Limits {
    let mut l = Limits::default();
    f(&mut l);
    l
}

#[test]
fn a_statement_may_be_exactly_as_long_as_its_bound() {
    let sql = "select * from t";
    parse(sql, &limits(|l| l.max_statement_bytes = sql.len())).expect("at the bound");
    let said = parse(sql, &limits(|l| l.max_statement_bytes = sql.len() - 1))
        .expect_err("one over")
        .to_json();
    assert_eq!(
        said["error"]["details"],
        format!(
            "The statement is past its bound: statement bytes (at most {})",
            sql.len() - 1
        )
    );
}

#[test]
fn a_statement_that_is_not_a_query_is_named_so_only_within_its_bound() {
    let sql = "insert into t values (1)";
    let said = parse(sql, &Limits::default())
        .expect_err("refused")
        .to_json();
    assert!(
        said["error"]["details"]
            .as_str()
            .is_some_and(|d| d.starts_with("Query must start with")),
        "{said}"
    );
    let said = parse(sql, &limits(|l| l.max_statement_bytes = 5))
        .expect_err("refused")
        .to_json();
    assert!(
        said["error"]["details"]
            .as_str()
            .is_some_and(|d| d.starts_with("The statement is past its bound")),
        "{said}"
    );
}

#[test]
fn identifiers_may_be_exactly_as_long_as_their_bound() {
    let l = limits(|l| l.max_ident = 6);
    parse("select abcdef from t", &l).expect("a word at the bound");
    parse("select `abcdef` from t", &l).expect("a quoted name at the bound");
    parse("select \"abcdef\" from t", &l).expect("a double-quoted name at the bound");
    for sql in [
        "select abcdefg from t",
        "select `abcdefg` from t",
        "select \"abcdefg\" from t",
    ] {
        let said = parse(sql, &l).expect_err("one over").to_json();
        assert_eq!(
            said["error"]["details"],
            "The statement is past its bound: identifier length (at most 6)",
            "{sql}"
        );
    }
}

#[test]
fn a_minus_and_a_slash_are_operators_until_they_open_a_comment() {
    let plain = format!(
        "{:?}",
        parse("select a from t where b = 1", &Limits::default())
    );
    for sql in [
        "select a from t where b = 1 -- a comment",
        "select a from t /* a comment */ where b = 1",
        "select a from t where b = 1 /* a comment */",
    ] {
        assert_eq!(
            format!("{:?}", parse(sql, &Limits::default())),
            plain,
            "{sql}"
        );
    }
    for sql in [
        "select a / 2 from t",
        "select a - 2 from t",
        "select a/2, a-2 from t",
    ] {
        parse(sql, &Limits::default()).unwrap_or_else(|e| panic!("{sql}: {}", e.to_json()));
    }
    // a star or a slash inside a comment does not end it
    for sql in [
        "select a from t /* x * y */ where b = 1",
        "select a from t /* x / y */ where b = 1",
        "select a from t /* x ** y **/ where b = 1",
    ] {
        assert_eq!(
            format!("{:?}", parse(sql, &Limits::default())),
            format!(
                "{:?}",
                parse("select a from t where b = 1", &Limits::default())
            ),
            "{sql}"
        );
    }
    // a comment left open
    assert!(parse("select a from t /* open", &Limits::default()).is_err());
    // the comment ends at the line's end, not before it
    parse("select a -- one\nfrom t", &Limits::default()).expect("two lines");
}

#[test]
fn a_dot_starts_a_name_only_where_no_name_precedes_it() {
    let l = Limits::default();
    // `.kibana` is a name, so the statement reads as a join, which is refused for that
    // and not for a stray dot.
    let said = parse("select * from t, .kibana", &l)
        .expect_err("a join")
        .to_json();
    assert!(
        said["error"]["details"]
            .as_str()
            .is_some_and(|d| d.contains("a join")),
        "{said}"
    );
    // a name may start with a dot after a symbol, and a `(` before a word is a `(`
    let said = parse("select a from t where b = .c", &l)
        .expect_err("a name is not a literal")
        .to_json();
    assert!(
        said["error"]["details"]
            .as_str()
            .is_some_and(|d| d.contains("only a literal")),
        "{said}"
    );
    // after a comma a dotted word is one name
    let dotted = format!("{:?}", parse("select a, .b from t", &l));
    assert!(dotted.contains(r#"Field(".b","#), "{dotted}");
    let paren = format!("{:?}", parse("select a, (b) from t", &l));
    assert!(paren.contains(r#"Expr(Field("b")"#), "{paren}");
    // `a.b` is one path however it is spaced
    assert_eq!(
        format!("{:?}", parse("select a.b from t", &l)),
        format!("{:?}", parse("select a . b from t", &l))
    );
    assert_eq!(
        format!("{:?}", parse("select `a`.b from t", &l)),
        format!("{:?}", parse("select `a` . b from t", &l))
    );
}

#[test]
fn a_number_has_a_fraction_only_when_digits_follow_its_dot() {
    let l = Limits::default();
    assert!(parse("select 1.5 from t", &l).is_ok());
    assert!(parse("select 1.e from t", &l).is_err());
    // a digit after something that is not a dot is another token: the word `x2` follows `1`
    let said = parse("select 1x2 from t", &l)
        .expect_err("two tokens")
        .to_json();
    assert_eq!(said["error"]["details"], "ERROR. token : X2, pos : 10");
}

#[test]
fn a_syntax_error_names_where_the_token_is() {
    let l = Limits::default();
    for (sql, details) in [
        ("select from", "ERROR. token : FROM, pos : 11"),
        ("select a from t where = 1", "ERROR. token : =, pos : 23"),
    ] {
        let said = parse(sql, &l).expect_err("refused").to_json();
        assert_eq!(said["error"]["details"], details, "{sql}");
    }
}

#[test]
fn like_matches_whole_names_by_wildcards() {
    for (pattern, text, want) in [
        ("abc", "abc", true),
        ("abc", "abcd", false),
        ("abcd", "abc", false),
        ("a%", "a", true),
        ("a%", "abc", true),
        ("%c", "abc", true),
        ("%c", "abd", false),
        ("a%c", "abbc", true),
        ("a_c", "abc", true),
        ("a_c", "ac", false),
        ("a_c", "abcd", false),
        ("%a%b%", "xaxbx", true),
        ("%a%b%", "xbxax", false),
        ("%", "", true),
        ("", "", true),
        ("", "a", false),
        ("a%%", "a", true),
        ("a%b", "ab", true),
        ("a%b", "a", false),
    ] {
        assert_eq!(like(pattern, text), want, "{pattern} against {text}");
    }
}

#[test]
fn describe_many_keeps_only_the_columns_the_pattern_matches() {
    let mapping = Mapping::from_json(&json!({
        "properties": {"name": {"type": "keyword"}, "age": {"type": "long"}, "nick": {"type": "keyword"}}
    }))
    .expect("maps");
    let rows = |pattern: Option<&str>| -> Vec<String> {
        let out = describe_many("c", &[("t", &mapping)], pattern, 100).expect("describes");
        let v: serde_json::Value = serde_json::from_str(&out).expect("json");
        v["datarows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r[3].as_str().expect("a column name").to_owned())
            .collect()
    };
    assert_eq!(rows(None).len(), 3);
    let mut some = rows(Some("n%"));
    some.sort();
    assert_eq!(some, ["name", "nick"]);
    assert_eq!(rows(Some("age")), ["age"]);
}

#[test]
fn a_mapping_may_nest_to_its_depth_and_no_further() {
    let nest = |levels: usize| {
        let mut m = json!({"type": "keyword"});
        for _ in 0..levels {
            m = json!({"properties": {"o": m}});
        }
        m
    };
    let deepest = (1..60)
        .take_while(|n| Mapping::from_json(&nest(*n)).is_ok())
        .last()
        .expect("some depth is read");
    assert!(Mapping::from_json(&nest(deepest + 1)).is_err());
    assert_eq!(deepest, 33, "the nesting the bound allows");
}

#[test]
fn a_boost_that_is_not_a_number_is_refused_where_the_field_list_goes_on() {
    let sql = "select * from t where multi_match(['a^zz', b], 'q')";
    let said = parse(sql, &Limits::default())
        .expect_err("refused")
        .to_json();
    assert_eq!(said["error"]["details"], "ERROR. token : A^ZZ, pos : 45");
}
