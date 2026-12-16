//! docs/specs/search-limits: `timeout`, `cancel_after_time_interval` and the cancel flag.

use std::io;

use super::coordinate::{grant, run, two};

#[test]
fn a_spent_timeout_leaves_out_the_shards_after_the_first_and_says_timed_out() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_timeout(1);
    std::thread::sleep(std::time::Duration::from_millis(10));
    let _held = oss_node::search::stop::install(&control);
    let body = r#"{"query":{"term":{"title":"brown"}}}"#;
    let late = run(&node, "two", 2, body, &grant).expect("answers what it has");
    assert!(late.contains(r#""timed_out":true"#), "{late}");
    // The second shard was never asked, and stock counts both as successful.
    assert!(
        late.contains(r#""_shards":{"total":2,"successful":2,"skipped":0,"failed":0}"#),
        "{late}"
    );
    // The first shard is asked, and its own collection stops at the spent
    // timeout: it holds no more than its two hits, and the second shard none.
    assert!(
        late.contains(r#""total":{"value":0,"relation":"eq"}"#)
            || late.contains(r#""total":{"value":2,"relation":"eq"}"#),
        "{late}"
    );
}

#[test]
fn a_timeout_not_yet_spent_changes_nothing() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_timeout(600_000);
    let _held = oss_node::search::stop::install(&control);
    let both = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect("two shards");
    assert!(both.contains(r#""timed_out":false"#), "{both}");
    assert!(
        both.contains(r#""total":{"value":4,"relation":"eq"}"#),
        "{both}"
    );
}

#[test]
fn a_cancelled_search_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.cancel();
    let _held = oss_node::search::stop::install(&control);
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect_err("cancelled");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}

#[test]
fn a_search_cancelled_after_its_time_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_cancel_after(1);
    std::thread::sleep(std::time::Duration::from_millis(10));
    let _held = oss_node::search::stop::install(&control);
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &grant,
    )
    .expect_err("cancelled by its time");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}

#[test]
fn a_search_cancelled_after_every_shard_answered_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    let _held = oss_node::search::stop::install(&control);
    // Each shard reserves its hits after it has passed its stop check, so the
    // cancel set on the second reserve lands when no shard is left to refuse.
    let reserves = std::sync::atomic::AtomicUsize::new(0);
    let reserve = |_: usize| -> io::Result<()> {
        if reserves.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            control.cancel();
        }
        Ok(())
    };
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &reserve,
    )
    .expect_err("cancelled once both shards had answered");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}

/// Sends a search whose body arrives 50 ms after its head, so the search has
/// run well past a millisecond before it reads its query.
fn slow_search(addr: std::net::SocketAddr, target: &str, body: &str) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(addr).expect("connects");
    s.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .expect("timeout");
    let head = format!(
        "POST {target} HTTP/1.1\r\nhost: test\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).expect("head");
    std::thread::sleep(std::time::Duration::from_millis(50));
    s.write_all(body.as_bytes()).expect("body");
    let mut text = String::new();
    s.read_to_string(&mut text).expect("reply");
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .expect("status");
    (status, text)
}

#[test]
fn the_url_cancel_interval_cancels_a_search_over_two_shards_and_over_one() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let body = r#"{"query":{"term":{"title":"brown"}}}"#;
    for index in ["two", "compat-term"] {
        let (status, text) = slow_search(
            node.addr(),
            &format!("/{index}/_search?cancel_after_time_interval=1ms"),
            body,
        );
        assert_eq!(status, 400, "{index}: {text}");
        assert!(text.contains("task_cancelled_exception"), "{index}: {text}");
        let (status, text) = slow_search(node.addr(), &format!("/{index}/_search"), body);
        assert_eq!(status, 200, "{index} without the interval: {text}");
    }
}

#[test]
fn a_body_timeout_marks_a_slow_search_over_two_shards_timed_out() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let (status, text) = slow_search(
        node.addr(),
        "/two/_search",
        r#"{"timeout":"1ms","query":{"term":{"title":"brown"}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""timed_out":true"#), "{text}");
}

#[test]
fn a_body_timeout_marks_a_slow_search_of_one_shard_timed_out() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let (status, text) = slow_search(
        node.addr(),
        "/compat-term/_search",
        r#"{"timeout":"1ms","query":{"term":{"title":"brown"}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""timed_out":true"#), "{text}");
    let (status, text) = slow_search(
        node.addr(),
        "/compat-term/_search",
        r#"{"query":{"term":{"title":"brown"}}}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""timed_out":false"#), "{text}");
}

#[test]
fn a_search_cancelled_while_its_first_shard_is_about_to_collect_fails_whole() {
    let node = two("compat-term", "compat-term-uuid", "two");
    let control = oss_node::search::stop::Control::new();
    control.set_timeout(600_000);
    let _held = oss_node::search::stop::install(&control);
    // The first reserve is the shard's own, made after its stop check and
    // before it collects: the cancel lands inside the shard.
    let reserves = std::sync::atomic::AtomicUsize::new(0);
    let reserve = |_: usize| -> io::Result<()> {
        if reserves.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            control.cancel();
        }
        Ok(())
    };
    let said = run(
        &node,
        "two",
        2,
        r#"{"query":{"term":{"title":"brown"}}}"#,
        &reserve,
    )
    .expect_err("cancelled inside the first shard");
    assert!(said.contains("task_cancelled_exception"), "{said}");
}
