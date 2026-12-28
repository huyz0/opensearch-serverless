//! The clause limit of the `intervals` query; compiled only under
//! `#[cfg(test)]`.

use super::{build_failure, built};

fn assert_too_many(body: &str) {
    let f = build_failure(body);
    assert_eq!(f.kind, "too_many_nested_clauses", "{f:?}");
    assert_eq!(
        f.reason,
        "Query contains too many nested clauses; maxClauseCount is set to 1024"
    );
}

#[test]
fn past_the_clause_limit_a_query_is_refused_before_it_is_built() {
    // A text of more terms than the limit.
    let words = (0..1025)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_too_many(&format!(r#"{{"t":{{"match":{{"query":"{words}"}}}}}}"#));
    let words = (0..1024)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(built(&format!(r#"{{"t":{{"match":{{"query":"{words}"}}}}}}"#)).is_ok());
    // A pinned text likewise.
    let words = (0..1025)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_too_many(&format!(r#"{{"p":{{"match":{{"query":"{words}"}}}}}}"#));
    // A wide any_of.
    let rules = vec![r#"{"match":{"query":"a"}}"#; 1025].join(",");
    assert_too_many(&format!(
        r#"{{"t":{{"any_of":{{"intervals":[{rules}]}}}}}}"#
    ));
    // A no-overlap fold whose copies pass the limit: eleven rules of
    // ten words is 110 terms, folded to far more.
    let ten = (0..10)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let rule = format!(r#"{{"match":{{"query":"{ten}"}}}}"#);
    let rules = [rule.as_str(); 11].join(",");
    assert_too_many(&format!(
        r#"{{"t":{{"all_of":{{"intervals":[{rules}],"mode":"unordered_no_overlap"}}}}}}"#
    ));
    // A filter and its rule together.
    let half = (0..600)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_too_many(&format!(
        r#"{{"t":{{"match":{{"query":"{half}","filter":{{"containing":{{"match":{{"query":"{half}"}}}}}}}}}}}}"#
    ));
}

/// A phrase over a disjunction copies what follows once an alternative; a
/// filter nests that again. Every level is checked, so the copies stop at
/// the limit instead of doubling with the nesting.
#[test]
fn nested_phrases_over_disjunctions_stop_at_the_limit() {
    let mut inner = r#"{"match":{"query":"t"}}"#.to_owned();
    // 20 levels: as deep as the query depth limit allows, past the clause limit.
    for _ in 0..20 {
        inner = format!(
            r#"{{"match":{{"query":"t","filter":{{"containing":{{"all_of":{{"mode":"ordered","max_gaps":0,
            "intervals":[{{"any_of":{{"intervals":[{{"match":{{"query":"a b","mode":"ordered","max_gaps":0}}}},
            {{"match":{{"query":"c d","mode":"ordered","max_gaps":0}}}}]}}}},{inner}]}}}}}}}}}}"#
        );
    }
    assert_too_many(&format!(r#"{{"t":{inner}}}"#));
}
