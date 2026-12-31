//! docs/specs/search-tasks: a running search is a task that `_tasks` lists and
//! cancels, and one whose client disconnects is cancelled, on a booted node.

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

/// The search action name of a task.
const ACTION: &str = "indices:data/read/search";

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("50".to_owned()),
        _ => None,
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

/// A search that takes seconds: a script that turns a loop 900,000 times for
/// each of the documents `seed` writes.
fn slow_body() -> &'static str {
    r#"{"query":{"function_score":{"query":{"match_all":{}},"boost_mode":"replace","script_score":{"script":{"source":"long s = 0; for (long i = 0; i < 900000L; i++) { s += i; } return (s % 7) + 1;"}}}}}"#
}

fn seed(node: &Node) {
    seed_index(node, "logs", 2);
}

fn seed_index(node: &Node, name: &str, shards: u32) {
    let made = call(
        node,
        "PUT",
        &format!("/{name}"),
        Some(&format!(
            r#"{{"settings":{{"index":{{"number_of_shards":{shards}}}}}}}"#
        )),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let bulk: String = (0..20)
        .map(|n| format!("{{\"index\":{{\"_id\":\"{n}\"}}}}\n{{\"msg\":\"hello\"}}\n"))
        .collect();
    let put = call(
        node,
        "POST",
        &format!("/{name}/_bulk?refresh=true"),
        Some(&bulk),
    );
    assert_eq!(put.status, 200, "{}", put.text());
}

/// Starts the slow search in the background, tagged with `opaque`.
fn spawn_slow(addr: SocketAddr, opaque: &'static str) -> std::thread::JoinHandle<support::Reply> {
    spawn_to(addr, "/logs/_search", slow_body().to_owned(), opaque)
}

/// Posts `body` to `path` in the background, tagged with `opaque`.
fn spawn_to(
    addr: SocketAddr,
    path: &'static str,
    body: String,
    opaque: &'static str,
) -> std::thread::JoinHandle<support::Reply> {
    std::thread::spawn(move || {
        support::request_with(
            addr,
            "POST",
            path,
            Some(body.as_bytes()),
            None,
            &[("X-Opaque-Id", opaque)],
        )
    })
}

/// The id of the task of the search tagged `opaque`, once it is listed.
fn wait_listed(node: &Node, opaque: &str) -> String {
    wait_task(node, opaque, ACTION, "script_score")
}

/// The id of the task of `action` tagged `opaque` whose description holds `needle`.
fn wait_task(node: &Node, opaque: &str, action: &str, needle: &str) -> String {
    let started = Instant::now();
    loop {
        let listing = call(node, "GET", &format!("/_tasks?actions={action}"), None);
        let v: serde_json::Value = serde_json::from_slice(&listing.body).expect("json");
        if let Some(tasks) = v["nodes"]["n1"]["tasks"].as_object() {
            for (id, task) in tasks {
                // Listed from the head; its body is noted once read.
                let read = task["description"]
                    .as_str()
                    .is_some_and(|d| d.contains(needle));
                if task["headers"]["X-Opaque-Id"] == opaque && read {
                    assert_eq!(task["action"], action, "{v}");
                    assert_eq!(task["cancellable"], true, "{v}");
                    return id.clone();
                }
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "never listed: {v}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Painless {
    _held: std::sync::MutexGuard<'static, ()>,
}

impl Painless {
    fn on() -> Self {
        let held = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
        oss_reader::painless_switch::set_native_compile(true);
        Self { _held: held }
    }
}

// AC-1, AC-2, AC-4, AC-8
#[test]
fn a_slow_search_is_listed_and_a_cancel_by_id_fails_it() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-id");
    let node = boot(dir.path());
    seed(&node);
    let search = spawn_slow(node.addr(), "slow-1");
    let id = wait_listed(&node, "slow-1");
    let number: u64 = id.rsplit(':').next().unwrap().parse().expect("a number");
    assert!(number > 1 << 52 && number < 1 << 53, "{id}");
    let read = call(&node, "GET", &format!("/_tasks/{id}"), None);
    assert_eq!(read.status, 200, "{}", read.text());
    assert!(
        read.text().contains(r#""completed":false"#),
        "{}",
        read.text()
    );
    let cancel = call(&node, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    assert!(
        cancel.text().contains(r#""cancelled":true"#),
        "{}",
        cancel.text()
    );
    let answer = search.join().expect("the search ends");
    assert_eq!(answer.status, 400, "{}", answer.text());
    assert!(
        answer.text().contains("task_cancelled_exception"),
        "{}",
        answer.text()
    );
    let gone = call(&node, "GET", &format!("/_tasks/{id}"), None);
    assert_eq!(gone.status, 404, "{}", gone.text());
    let again = call(&node, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(again.status, 404, "{}", again.text());
}

// AC-3
#[test]
fn a_cancel_by_action_reaches_every_running_search() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-bulk");
    let node = boot(dir.path());
    seed(&node);
    let one = spawn_slow(node.addr(), "bulk-1");
    let two = spawn_slow(node.addr(), "bulk-2");
    wait_listed(&node, "bulk-1");
    wait_listed(&node, "bulk-2");
    let cancel = call(
        &node,
        "POST",
        &format!("/_tasks/_cancel?actions={ACTION}*"),
        None,
    );
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    for search in [one, two] {
        let answer = search.join().expect("the search ends");
        assert_eq!(answer.status, 400, "{}", answer.text());
        assert!(answer.text().contains("task_cancelled_exception"));
    }
}

/// Sends the slow search and returns the connection with the answer unread.
fn send_and_hold(addr: SocketAddr, opaque: &str) -> TcpStream {
    use std::io::Write;
    let body = slow_body();
    let mut s = TcpStream::connect(addr).expect("connects");
    let head = format!(
        "POST /logs/_search HTTP/1.1\r\nhost: test\r\nx-opaque-id: {opaque}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("head");
    s.write_all(body.as_bytes()).expect("body");
    s
}

fn disconnected(node: &Node) -> u64 {
    let r = call(node, "GET", "/_insights/live_queries?local=true", None);
    let v: serde_json::Value = serde_json::from_slice(&r.body).expect("json");
    v["x_serverless_disconnected"].as_u64().expect("a count")
}

// AC-7, AC-8, AC-11
#[test]
fn a_search_whose_client_disconnects_is_cancelled_and_counted() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-gone");
    let node = boot(dir.path());
    seed(&node);
    let put = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"serverless.search.disconnect_check_millis":50,"serverless.search.cancel_on_disconnect":true}}"#,
        ),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    std::thread::sleep(Duration::from_millis(300));
    // A client that stays connected is not cancelled.
    let stays = spawn_slow(node.addr(), "stays");
    wait_listed(&node, "stays");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(disconnected(&node), 0);
    let answer = stays.join().expect("ends");
    assert_eq!(answer.status, 200, "{}", answer.text());
    // One that closes is.
    let held = send_and_hold(node.addr(), "leaves");
    wait_listed(&node, "leaves");
    drop(held);
    let started = Instant::now();
    while disconnected(&node) == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "never cancelled"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(disconnected(&node), 1);
}

// AC-7, AC-11: with the switch off (its default) a client that goes does not cancel its search.
#[test]
fn with_the_switch_off_a_client_that_goes_leaves_its_search_running() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-off");
    let node = boot(dir.path());
    seed(&node);
    let put = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.search.disconnect_check_millis":50}}"#),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    std::thread::sleep(Duration::from_millis(300));
    let held = send_and_hold(node.addr(), "leaves");
    wait_listed(&node, "leaves");
    drop(held);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(disconnected(&node), 0);
}

// AC-4: with the shard check in place a one-shard search stops mid-shard.
#[test]
fn a_one_shard_search_cancelled_while_its_shard_runs_fails() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-one");
    let node = boot(dir.path());
    seed_index(&node, "one", 1);
    let search = spawn_to(node.addr(), "/one/_search", slow_body().to_owned(), "one-1");
    let id = wait_task(&node, "one-1", ACTION, "script_score");
    let cancel = call(&node, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    let answer = search.join().expect("the search ends");
    assert_eq!(answer.status, 400, "{}", answer.text());
    assert!(
        answer.text().contains("task_cancelled_exception"),
        "{}",
        answer.text()
    );
}

// AC-12
#[test]
fn an_msearch_is_one_task_and_a_cancel_fails_its_items() {
    let _painless = Painless::on();
    let dir = TempDir::new("boot-search-tasks-msearch");
    let node = boot(dir.path());
    seed(&node);
    let body: String = (0..3)
        .map(|_| format!("{{\"index\":\"logs\"}}\n{}\n", slow_body()))
        .collect();
    let search = spawn_to(node.addr(), "/_msearch", body, "multi-1");
    let id = wait_task(&node, "multi-1", "indices:data/read/msearch", "");
    let cancel = call(&node, "POST", &format!("/_tasks/{id}/_cancel"), None);
    assert_eq!(cancel.status, 200, "{}", cancel.text());
    let answer = search.join().expect("the msearch ends");
    let v: serde_json::Value = serde_json::from_slice(&answer.body).expect("json");
    let items = v["responses"].as_array().expect("responses");
    assert_eq!(items.len(), 3, "{v}");
    for item in items {
        assert!(item.to_string().contains("task_cancelled_exception"), "{v}");
    }
}
