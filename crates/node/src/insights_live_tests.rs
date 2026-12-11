use super::*;

fn start(indices: &str, tenant: &str, opaque: &str) -> Start {
    Start {
        at_millis: 1_000,
        indices: indices.to_owned(),
        tenant: tenant.to_owned(),
        opaque_id: opaque.to_owned(),
        trace_id: String::new(),
        tally: None,
    }
}

fn listed(table: &LiveTable, filter: &Filter<'_>, size: usize) -> Vec<serde_json::Value> {
    let body = table.body("n1", filter, size);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("json");
    v["live_queries"].as_array().expect("a list").clone()
}

// docs/specs/query-insights-live AC-1
#[test]
fn a_running_search_is_listed_with_its_body_and_gone_when_its_guard_drops() {
    let table = LiveTable::new();
    let guard = table.begin(10, || start("logs,metrics", "acme", "job-7"));
    body_noted(r#"{"query":{"match_all":{}}}"#);
    let rows = listed(&table, &Filter::default(), 10);
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r["node_id"], "n1");
    assert_eq!(r["indices"], serde_json::json!(["logs", "metrics"]));
    assert_eq!(r["labels"]["X-Opaque-Id"], "job-7");
    assert_eq!(r["x_serverless"]["tenant"], "acme");
    assert_eq!(r["x_serverless"]["phase"], "coordinating");
    assert!(r["source"].as_str().unwrap().contains("match_all"));
    assert!(r["id"].as_str().unwrap().starts_with("n1:"));
    drop(guard);
    assert!(table.is_empty());
    body_noted("after the guard: noted nowhere");
    assert!(listed(&table, &Filter::default(), 10).is_empty());
}

// docs/specs/query-insights-live AC-2
#[test]
fn the_longest_running_is_first_and_filters_apply_before_the_cut() {
    let table = LiveTable::new();
    let first = table.begin(10, || start("a", "t1", "x"));
    std::thread::sleep(std::time::Duration::from_millis(15));
    let second = table.begin(10, || start("b", "t2", "y"));
    std::thread::sleep(std::time::Duration::from_millis(5));
    let third = table.begin(10, || start("c", "t2", "y"));
    let all = listed(&table, &Filter::default(), 10);
    let order: Vec<&str> = all
        .iter()
        .map(|r| r["indices"][0].as_str().unwrap())
        .collect();
    assert_eq!(order, ["a", "b", "c"]);
    let only = Filter {
        tenant: Some("t2"),
        ..Filter::default()
    };
    let one = listed(&table, &only, 1);
    assert_eq!(one.len(), 1);
    assert_eq!(
        one[0]["indices"][0], "b",
        "t2's longest, though t1's ran longer"
    );
    let id = Filter {
        opaque_id: Some("nobody"),
        ..Filter::default()
    };
    assert!(listed(&table, &id, 10).is_empty());
    drop((first, second, third));
}

// docs/specs/query-insights-live AC-3
#[test]
fn past_the_table_cap_a_search_is_counted_not_tracked_and_zero_tracks_none() {
    let table = LiveTable::new();
    let a = table.begin(2, || start("a", "", ""));
    let b = table.begin(2, || start("b", "", ""));
    let c = table.begin(2, || start("c", "", ""));
    assert_eq!(table.len(), 2);
    assert_eq!(table.untracked(), 1);
    drop(c);
    assert_eq!(table.len(), 2, "an untracked search takes nothing out");
    drop(a);
    let d = table.begin(2, || start("d", "", ""));
    assert_eq!(table.len(), 2);
    let none = table.begin(0, || start("e", "", ""));
    assert_eq!(table.len(), 2, "0 tracks none");
    drop((b, d, none));
    assert!(table.is_empty());
    let body = table.body("n1", &Filter::default(), 10);
    assert!(String::from_utf8_lossy(&body).contains("\"x_serverless_untracked\":1"));
}

#[test]
#[ignore = "a measurement"]
fn tracking_cost() {
    let table = LiveTable::new();
    let n = 2_000_000u64;
    let began = std::time::Instant::now();
    for k in 0..n {
        let g = table.begin(10_000, || {
            start("logs-2026", "tenant-12", &format!("job-{}", k % 7))
        });
        std::hint::black_box(&g);
    }
    println!(
        "live begin and end: {} ns each (includes one short string)",
        began.elapsed().as_nanos() / u128::from(n)
    );
}

// docs/specs/query-insights-live AC-2: a large table cut to a small size.
#[test]
fn a_large_table_cut_to_a_small_size_answers_that_size() {
    let table = LiveTable::new();
    let guards: Vec<_> = (0..5_000)
        .map(|i| table.begin(10_000, || start("main", "", &format!("job-{}", i % 7))))
        .collect();
    assert_eq!(listed(&table, &Filter::default(), 3).len(), 3);
    drop(guards);
    assert!(table.is_empty());
}

// docs/specs/query-insights-live AC-1: a search that panics is taken out too.
#[test]
fn a_search_that_panics_is_taken_out_of_the_table() {
    let table = LiveTable::new();
    let t = Arc::clone(&table);
    let result = std::panic::catch_unwind(move || {
        let _running = t.begin(10, || start("main", "", "boom"));
        panic!("a failing search");
    });
    assert!(result.is_err());
    assert!(table.is_empty());
}

// docs/specs/query-insights-trace AC-2: a trace id filters the live list and
// is written on each entry.
#[test]
fn a_trace_id_filters_the_live_list_and_is_written_on_the_entry() {
    let table = LiveTable::new();
    let mut a = start("main", "", "job");
    a.trace_id = "aaaa".to_owned();
    let mut b = start("main", "", "job");
    b.trace_id = "bbbb".to_owned();
    let _ga = table.begin(10, || a);
    let _gb = table.begin(10, || b);
    let only = Filter {
        trace_id: Some("bbbb"),
        ..Filter::default()
    };
    let rows = listed(&table, &only, 10);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["x_serverless"]["trace_id"], "bbbb");
}
