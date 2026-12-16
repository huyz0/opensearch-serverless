//! AC-4, AC-5, AC-6, AC-8: `HAVING`, paging, refusals and no scripts (provisional: the
//! expected values are hand-written; the recorded corpus holds the stock comparison).

use oss_query::{Limits, Statement, parse, plan, rows};
use serde_json::{Value, json};

fn planned(sql: &str) -> Result<oss_query::Plan, oss_query::Error> {
    let Statement::Select(sel) = parse(sql, &Limits::default())? else {
        panic!()
    };
    let mapping = oss_query::Mapping::from_json(&json!({"properties": {
        "city": {"type": "keyword"}, "age": {"type": "long"}, "bio": {"type": "text"}
    }}))
    .unwrap();
    plan(&sel, &mapping, 200)
}

#[test]
fn a_grouped_statement_pages_while_the_answer_has_an_after_key() {
    let p = planned("SELECT city, count(*) FROM t GROUP BY city").unwrap();
    assert!(p.is_paged());
    let full =
        json!({"aggregations": {"composite_buckets": {"buckets": [], "after_key": {"city": "x"}}}});
    let next = p.next_page(&full).unwrap();
    assert_eq!(
        next["aggregations"]["composite_buckets"]["composite"]["after"],
        json!({"city": "x"})
    );
    assert_eq!(next["size"], 0);
    let last = json!({"aggregations": {"composite_buckets": {"buckets": []}}});
    assert!(p.next_page(&last).is_none());
    assert!(!planned("SELECT count(*) FROM t").unwrap().is_paged());
}

#[test]
fn having_keeps_the_buckets_that_pass_and_takes_an_alias() {
    let p = planned("SELECT city, count(*) AS c FROM t GROUP BY city HAVING c >= 2").unwrap();
    let answer = json!({"aggregations": {"composite_buckets": {"buckets": [
        {"key": {"city": "x"}, "doc_count": 3, "count(*)": {"value": 3}},
        {"key": {"city": "y"}, "doc_count": 1, "count(*)": {"value": 1}},
        {"key": {"city": null}, "doc_count": 2, "count(*)": {"value": 2}}
    ]}}});
    assert_eq!(
        rows(&p, &answer).unwrap(),
        vec![vec![json!("x"), json!(3)], vec![Value::Null, json!(2)]]
    );
    let by_call =
        planned("SELECT city, count(*) FROM t GROUP BY city HAVING count(*) > 2").unwrap();
    assert_eq!(
        rows(&by_call, &answer).unwrap(),
        vec![vec![json!("x"), json!(3)]]
    );
}

#[test]
fn what_the_slice_does_not_serve_is_a_400() {
    for sql in [
        "SELECT city, count(*) FROM t GROUP BY city HAVING nope > 1",
        "SELECT sum(city) FROM t",
        "SELECT city, sum(bio) FROM t GROUP BY city",
        "SELECT bio, count(*) FROM t GROUP BY bio",
        "SELECT age, count(*) FROM t GROUP BY city",
        "SELECT * FROM t GROUP BY city",
        "SELECT count(*) FROM t ORDER BY city",
        "SELECT count(distinct age), count(distinct city) FROM t",
        "SELECT count(distinct *) FROM t",
        "SELECT stddev_pop(city) FROM t",
        "SELECT dc(city) FROM t",
        "SELECT distinct_count(city) FROM t",
    ] {
        let err = planned(sql)
            .err()
            .unwrap_or_else(|| panic!("served: {sql}"));
        assert_eq!(err.status(), 400, "{sql}");
    }
}

// docs/specs/sql-agg-stats AC-1, AC-2: the bodies and the member of the answer each reads.
#[test]
fn distinct_counts_and_variances_lower_and_read_their_member() {
    let p = planned(
        "SELECT count(distinct city), var_samp(age), var_pop(age), variance(age), \
         stddev_samp(age), stddev_pop(age), stddev(age) FROM t",
    )
    .unwrap();
    let aggs = &p.body()["aggregations"];
    assert_eq!(
        aggs["count(distinct city)"],
        json!({"cardinality": {"field": "city"}})
    );
    for name in [
        "var_samp(age)",
        "var_pop(age)",
        "variance(age)",
        "stddev_samp(age)",
        "stddev_pop(age)",
        "stddev(age)",
    ] {
        assert_eq!(
            aggs[name],
            json!({"extended_stats": {"field": "age", "sigma": 2.0}}),
            "{name}"
        );
    }
    let stats = json!({"variance_sampling": 1.5, "variance_population": 2.5,
        "std_deviation_sampling": 3.5, "std_deviation_population": 4.5});
    let answer = json!({"aggregations": {"count(distinct city)": {"value": 3},
        "var_samp(age)": stats, "var_pop(age)": stats, "variance(age)": stats,
        "stddev_samp(age)": stats, "stddev_pop(age)": stats, "stddev(age)": stats}});
    assert_eq!(
        rows(&p, &answer).unwrap(),
        vec![vec![
            json!(3),
            json!(1.5),
            json!(2.5),
            json!(2.5),
            json!(3.5),
            json!(4.5),
            json!(4.5)
        ]]
    );
    let none = json!({"aggregations": {"count(distinct city)": {"value": 0},
        "var_samp(age)": {"variance_sampling": null}, "var_pop(age)": {}, "variance(age)": {},
        "stddev_samp(age)": {}, "stddev_pop(age)": {}, "stddev(age)": {}}});
    assert_eq!(rows(&p, &none).unwrap()[0][1], Value::Null);
    assert_eq!(rows(&p, &none).unwrap()[0][0], json!(0));
}

#[test]
fn a_distinct_count_names_its_column_as_written_and_a_text_field_uses_its_keyword() {
    let p = planned("SELECT count(distinct age) AS n FROM t").unwrap();
    assert!(
        p.body()["aggregations"]
            .get("count(distinct age)")
            .is_some()
    );
    let p = oss_query::parse_ppl(
        "source=t | stats dc(age), distinct_count(age) by city",
        &Limits::default(),
    )
    .unwrap();
    let mapping = oss_query::Mapping::from_json(&json!({"properties": {
        "city": {"type": "keyword"}, "age": {"type": "long"}}}))
    .unwrap();
    let p = plan(&p, &mapping, 200).unwrap();
    let comp = &p.body()["aggregations"]["composite_buckets"]["aggregations"];
    assert_eq!(comp["dc(age)"], json!({"cardinality": {"field": "age"}}));
    assert_eq!(
        comp["distinct_count(age)"],
        json!({"cardinality": {"field": "age"}})
    );
    let kw = oss_query::Mapping::from_json(&json!({"properties": {
        "bio": {"type": "text", "fields": {"keyword": {"type": "keyword"}}}}}))
    .unwrap();
    let sel = oss_query::parse_ppl("source=t | stats dc(bio)", &Limits::default()).unwrap();
    let p = plan(&sel, &kw, 200).unwrap();
    assert_eq!(
        p.body()["aggregations"]["dc(bio)"],
        json!({"cardinality": {"field": "bio.keyword"}})
    );
}

#[test]
fn no_aggregate_body_holds_a_script() {
    for sql in [
        "SELECT count(*), sum(age), avg(age), min(age), max(age) FROM t WHERE city = 'x'",
        "SELECT DISTINCT city FROM t",
        "SELECT city, avg(age) FROM t GROUP BY city ORDER BY city DESC",
    ] {
        assert!(
            !planned(sql).unwrap().body().to_string().contains("script"),
            "{sql}"
        );
    }
}

#[test]
fn distinct_is_a_composite_with_no_sub_aggregations() {
    let body = planned("SELECT DISTINCT city FROM t")
        .unwrap()
        .body()
        .clone();
    let comp = &body["aggregations"]["composite_buckets"];
    assert!(comp.get("aggregations").is_none());
    assert_eq!(
        comp["composite"]["sources"][0]["city"]["terms"]["missing_bucket"],
        true
    );
}
