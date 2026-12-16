use super::*;
use crate::search_task::SearchTasks;

fn start(indices: &str, tenant: &str, opaque: &str) -> Start {
    Start {
        at_millis: 1_000,
        indices: indices.to_owned(),
        tenant: tenant.to_owned(),
        opaque_id: opaque.to_owned(),
        ..Start::default()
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

fn tracked(owner: Option<&str>, opaque: &str) -> (Start, Arc<Control>) {
    let control = Control::new();
    let mut s = start("logs", "", opaque);
    s.owner = owner.map(str::to_owned);
    s.control = Some(Arc::clone(&control));
    (s, control)
}

// docs/specs/search-tasks AC-1, AC-4
#[test]
fn a_tracked_search_is_a_task_numbered_above_the_by_query_range() {
    let table = LiveTable::new();
    let (s, _control) = tracked(Some("amy"), "job-1");
    let guard = table.begin(10, || s);
    body_noted(r#"{"query":{"match_all":{}}}"#);
    let rows = table.running(Some("amy"));
    assert_eq!(rows.len(), 1);
    let t = &rows[0];
    assert!(t.number > 1 << 52 && t.number < 1 << 53, "{}", t.number);
    assert_eq!(t.action, "indices:data/read/search");
    assert_eq!(t.opaque_id, "job-1");
    assert!(
        t.description.starts_with("indices[logs], source[{"),
        "{}",
        t.description
    );
    assert_eq!(
        table.find(t.number, Some("amy")).expect("found").number,
        t.number
    );
    drop(guard);
    assert!(table.running(Some("amy")).is_empty());
    assert!(table.find(t.number, Some("amy")).is_none());
}

// docs/specs/search-tasks AC-12
#[test]
fn a_msearch_is_one_task_of_its_own_action() {
    let table = LiveTable::new();
    let (mut s, _control) = tracked(Some("amy"), "");
    s.msearch = true;
    let _guard = table.begin(10, || s);
    assert_eq!(
        table.running(Some("amy"))[0].action,
        "indices:data/read/msearch"
    );
}

// docs/specs/search-tasks AC-5
#[test]
fn only_the_owner_sees_and_cancels_a_search() {
    let table = LiveTable::new();
    let (s, control) = tracked(Some("amy"), "");
    let _guard = table.begin(10, || s);
    let number = table.running(Some("amy"))[0].number;
    assert!(table.running(Some("bob")).is_empty());
    assert!(
        table.running(None).is_empty(),
        "a peer naming no viewer sees none"
    );
    assert!(table.find(number, Some("bob")).is_none());
    table.cancel(&[number], Some("bob"), 5);
    table.cancel(&[number], None, 5);
    assert!(!control.is_cancelled());
    table.cancel(&[number], Some("amy"), 7);
    assert!(control.is_cancelled());
    table.cancel(&[number], Some("amy"), 9);
    assert_eq!(
        table.find(number, Some("amy")).unwrap().cancelled_at,
        Some(7),
        "the first time stays"
    );
    assert!(table.any_running(&[number]));
    drop(_guard);
    assert!(!table.any_running(&[number]));
}

#[test]
fn a_search_without_a_control_is_not_a_task() {
    let table = LiveTable::new();
    let _guard = table.begin(10, || start("logs", "", ""));
    assert!(table.running(None).is_empty());
}

fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("binds");
    let client =
        std::net::TcpStream::connect(listener.local_addr().expect("addr")).expect("connects");
    let (server, _) = listener.accept().expect("accepts");
    (server, client)
}

fn watched(table: &Arc<LiveTable>, server: &std::net::TcpStream) -> (Running, Arc<Control>) {
    let _scope = oss_rest::peer::enter(server);
    let (mut s, control) = tracked(Some("amy"), "");
    s.peer = oss_rest::peer::current();
    (table.begin(10, || s), control)
}

// docs/specs/search-tasks AC-7
#[test]
fn the_sweep_cancels_a_search_whose_client_closed_and_no_other() {
    let table = LiveTable::new();
    let (server_a, client_a) = pair();
    let (server_b, _client_b) = pair();
    let (_a, control_a) = watched(&table, &server_a);
    let (_b, control_b) = watched(&table, &server_b);
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(
        table.sweep(std::time::Duration::from_millis(10)),
        0,
        "nobody went"
    );
    drop(client_a);
    std::thread::sleep(std::time::Duration::from_millis(50));
    // Too young to be looked at.
    assert_eq!(table.sweep(std::time::Duration::from_secs(60)), 0);
    assert!(!control_a.is_cancelled());
    assert_eq!(table.sweep(std::time::Duration::from_millis(10)), 1);
    assert!(control_a.is_cancelled());
    assert!(!control_b.is_cancelled(), "its client is still there");
    assert_eq!(table.disconnected(), 1);
    // Counted once: a search already cancelled is not looked at again.
    assert_eq!(table.sweep(std::time::Duration::from_millis(10)), 0);
    assert_eq!(table.disconnected(), 1);
    let body: serde_json::Value =
        serde_json::from_slice(&table.body("n1", &Filter::default(), 10)).unwrap();
    assert_eq!(body["x_serverless_disconnected"], 1);
}
