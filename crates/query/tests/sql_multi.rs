//! docs/specs/sql-multi-index: `FROM a, b` names several indices. Provisional (hand-written).

use oss_query::{Limits, Statement, parse};

fn from_of(sql: &str) -> Result<Vec<String>, oss_query::Error> {
    match parse(sql, &Limits::default())? {
        Statement::Select(s) => Ok(s.index_names().to_vec()),
        _ => panic!("a select"),
    }
}

fn said(sql: &str) -> String {
    from_of(sql).expect_err(sql).details().to_owned()
}

#[test]
fn several_tables_are_read_in_order() {
    assert_eq!(from_of("select a from x, y , z").unwrap(), ["x", "y", "z"]);
    assert_eq!(from_of("select a from x").unwrap(), ["x"]);
}

#[test]
fn an_alias_beside_several_tables_is_refused() {
    assert!(said("select a from x t, y").contains("alias"));
    assert!(said("select a from x, y u").contains("alias"));
}

#[test]
fn the_table_count_is_bounded() {
    let ok: Vec<String> = (0..16).map(|i| format!("t{i}")).collect();
    assert_eq!(
        from_of(&format!("select a from {}", ok.join(",")))
            .unwrap()
            .len(),
        16
    );
    let many: Vec<String> = (0..17).map(|i| format!("t{i}")).collect();
    assert!(said(&format!("select a from {}", many.join(","))).contains("at most 16"));
}

#[test]
fn a_join_after_several_tables_is_refused() {
    assert!(said("select a from x, y join z on x.k = z.k").contains("JOIN"));
}
