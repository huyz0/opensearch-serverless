use super::*;

fn names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("n-{i:04}")).collect()
}

#[test]
fn a_report_reads_back_as_written() {
    let report = Report {
        owner: "route-1".to_owned(),
        changed_millis: 42,
        shadowed: Kind::of(vec!["b".to_owned(), "a\"q".to_owned()]),
        placeholders: Kind::of(names(3)),
        stuck: Kind::of(names(1)),
        fences: Kind::of(vec!["oss-release-x-r".to_owned()]),
        marks: Kind::of(names(2)),
        pipelines: Kind::of(vec!["logs".to_owned()]),
        failed: Some("java said 503".to_owned()),
    };
    assert_eq!(
        Report::parse(report.to_json().as_bytes()),
        Ok(report.clone())
    );
    let doc: serde_json::Value = serde_json::from_str(
        &Report {
            failed: None,
            ..report.clone()
        }
        .health()
        .expect("warns"),
    )
    .expect("json");
    for key in [
        "stuck_releases",
        "leftover_fences",
        "stale_release_marks",
        "default_pipelines",
    ] {
        assert!(doc[key]["count"].as_u64() > Some(0), "{key}");
    }
    assert!(Report::parse(br#"{"format":"2","owner":"x","changed_millis":1}"#).is_err());
    assert!(Report::parse(b"not json").is_err());
}

#[test]
fn a_kind_counts_every_name_and_keeps_the_first_sorted() {
    let mut all = names(MAX_NAMES + 5);
    all.reverse();
    let kind = Kind::of(all);
    assert_eq!(kind.count, (MAX_NAMES + 5) as u64);
    assert_eq!(kind.names.len(), MAX_NAMES);
    assert_eq!(kind.names.first().map(String::as_str), Some("n-0000"));
}

#[test]
fn health_shows_only_what_warns_with_its_first_names() {
    assert_eq!(Report::default().health(), None);
    let report = Report {
        owner: "route-1".to_owned(),
        changed_millis: 7,
        placeholders: Kind::of(names(SHOWN_NAMES + 3)),
        ..Report::default()
    };
    let shown = report.health().expect("warns");
    let doc: serde_json::Value = serde_json::from_str(&shown).expect("json");
    assert_eq!(doc["placeholders"]["count"], (SHOWN_NAMES + 3) as u64);
    assert_eq!(
        doc["placeholders"]["names"].as_array().map(Vec::len),
        Some(SHOWN_NAMES)
    );
    assert!(doc.get("shadowed").is_none());
    assert_eq!(doc["checked_by"], "route-1");
}

#[test]
fn warnings_compare_whoever_checked_and_when() {
    let a = Report {
        owner: "a".to_owned(),
        changed_millis: 1,
        shadowed: Kind::of(names(1)),
        ..Report::default()
    };
    let b = Report {
        owner: "b".to_owned(),
        changed_millis: 2,
        ..a.clone()
    };
    assert!(a.same_warnings(&b));
    assert!(!a.same_warnings(&Report::default()));
    for other in [
        Report {
            stuck: Kind::of(names(1)),
            ..b.clone()
        },
        Report {
            fences: Kind::of(names(1)),
            ..b.clone()
        },
        Report {
            marks: Kind::of(names(1)),
            ..b.clone()
        },
    ] {
        assert!(!a.same_warnings(&other));
        assert!(other.warns());
    }
}

#[test]
fn the_longest_names_still_fit_the_register() {
    let long: Vec<String> = (0..MAX_NAMES + 10)
        .map(|i| format!("{i:04}{}", "x".repeat(251)))
        .collect();
    let report = Report {
        owner: "route-1".to_owned(),
        changed_millis: 1,
        shadowed: Kind::of(long.clone()),
        placeholders: Kind::of(long.clone()),
        stuck: Kind::of(long.clone()),
        fences: Kind::of(long.clone()),
        marks: Kind::of(long.clone()),
        pipelines: Kind::of(long),
        failed: Some("y".repeat(5_000)),
    };
    assert_eq!(report.shadowed.count, (MAX_NAMES + 10) as u64);
    assert!(report.shadowed.names.iter().map(String::len).sum::<usize>() <= NAME_BYTES);
    assert!(
        report.to_json().len() <= 64 << 10,
        "{}",
        report.to_json().len()
    );
}
