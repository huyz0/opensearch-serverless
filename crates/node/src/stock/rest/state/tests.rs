//! The local cluster state against what Java renders for the same recorded
//! states (`fixtures/java-renders.tsv`, written by `fixtures/StateRender.java`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::super::committed::Committed;
use super::super::health::compute::tests::recorded;
use super::{Ask, Metrics, answer, body};

const RENDERS: &str = include_str!("fixtures/java-renders.tsv");

fn ask(metric: &str, indices: &str) -> Ask {
    Ask {
        metrics: Metrics::parse(metric),
        indices: if indices == "_all" {
            Vec::new()
        } else {
            indices.split(',').map(str::to_owned).collect()
        },
        wait_for_metadata: None,
        wait: Duration::from_secs(60),
    }
}

#[test]
fn every_case_renders_as_java_renders_it_or_is_refused_for_a_failure() {
    let mut matched = 0;
    let mut refused = 0;
    for line in RENDERS.lines() {
        let mut cols = line.splitn(4, '\t');
        let (version, metric, indices, java) = (
            cols.next().expect("version"),
            cols.next().expect("metric"),
            cols.next().expect("indices"),
            cols.next().expect("json"),
        );
        let state = recorded(version.parse().expect("version"));
        match body(&ask(metric, indices), &state, None) {
            Ok(ours) => {
                let ours = String::from_utf8(ours).expect("utf-8");
                let at = ours
                    .bytes()
                    .zip(java.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                assert!(
                    ours == java,
                    "state {version}, metric {metric}, indices {indices}, from byte {at}:\n ours {}\njava {}",
                    &ours[at.saturating_sub(200)..(at + 200).min(ours.len())],
                    &java[at.saturating_sub(200)..(at + 200).min(java.len())]
                );
                matched += 1;
            }
            Err(e) => {
                let text = format!("{e:?}");
                assert!(
                    text.contains("the failure of an unassigned shard")
                        && java.contains("\"details\""),
                    "state {version}, metric {metric}, indices {indices}: {text}"
                );
                refused += 1;
            }
        }
    }
    assert_eq!((matched, refused), (107, 25), "cases matched and refused");
}

#[test]
fn metadata_and_all_are_metrics_this_node_does_not_render() {
    assert!(Metrics::parse("_all").metadata);
    assert!(Metrics::parse("version,metadata").metadata);
    // Java splits without trimming, so " metadata" is an unknown metric.
    assert!(!Metrics::parse("version, metadata").metadata);
    assert_eq!(Metrics::parse("nope,,"), Metrics::default());
}

#[test]
fn a_metadata_version_wait_ends_on_a_commit_or_times_out() {
    let committed = Arc::new(Committed::default());
    let first = recorded(16);
    let wanted = first.metadata.version + 1;
    super::super::view::publish(&committed, first);
    let mut waiting = ask("version", "_all");
    waiting.wait_for_metadata = Some(wanted);
    waiting.wait = Duration::from_millis(50);
    let started = Instant::now();
    let body = String::from_utf8(
        answer(&waiting, &committed, &super::super::Waiters::new(1)).expect("answer"),
    )
    .expect("utf-8");
    assert_eq!(
        body,
        r#"{"wait_for_timed_out":true,"cluster_name":"fixtures-mn"}"#
    );
    assert!(started.elapsed() >= Duration::from_millis(50));

    waiting.wait = Duration::from_secs(30);
    let later = Arc::clone(&committed);
    let commit = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        super::super::view::publish(&later, recorded(30));
    });
    let body = String::from_utf8(
        answer(&waiting, &committed, &super::super::Waiters::new(1)).expect("answer"),
    )
    .expect("utf-8");
    commit.join().expect("commit");
    assert!(
        body.starts_with(r#"{"wait_for_timed_out":false,"cluster_name":"fixtures-mn","#),
        "{body}"
    );
    assert!(body.contains(r#""version":30"#), "{body}");
}
