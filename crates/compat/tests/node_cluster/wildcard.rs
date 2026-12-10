//! Replays the wildcard field fixtures (fixtures/compat/wildcard, recorded from
//! stock OpenSearch 3.10.0) against an assembled node that indexes the
//! 10,000-line corpus itself.

use super::*;

fn replay_wildcard(name: &str) -> Vec<String> {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/wildcard"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(path, _)| path.ends_with(name))
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 1, "{name}");
    with_assembled_wildcard(false, false, false, false, true, |raw| {
        let mut target = Shell(raw, None, false);
        let report = run_suite(&mut target, &fixtures);
        report
            .fixtures
            .iter()
            .flat_map(|f| {
                f.steps
                    .iter()
                    .filter(|s| s.outcome != StepOutcome::Passed)
                    .map(move |s| {
                        let text = format!("{} / {}: {:?}", f.name, s.name, s.outcome);
                        text.chars().take(700).collect::<String>()
                    })
            })
            .collect()
    })
}

/// Steps where this node differs from stock today, each with the reason.
/// A step listed here must still differ (the list is a ratchet: fixing a
/// difference means deleting its row); every other step must match.
const KNOWN_GAPS: &[(&str, &str)] = &[
    // ACCEPTED: stock's reported total drops the empty value across segments (it lists 9,897 hits under a total of 9,896).
    ("search-wildcard.json", "wildcard: star only"),
    ("search-wildcard.json", "wildcard: three stars"),
    ("search-wildcard.json", "wildcard case-insensitive: ci star"),
    ("search-other.json", "prefix: star in prefix"),
    ("search-other.json", "prefix: empty"),
    ("search-other.json", "regexp: dot star"),
    ("search-other.json", "regexp: any string"),
    ("search-other.json", "exists"),
    // ACCEPTED: case folding of characters whose lower case differs in length (İ, Kelvin sign): ours is a superset.
    (
        "search-wildcard.json",
        "wildcard case-insensitive: ci istanbul",
    ),
    (
        "search-wildcard.json",
        "wildcard case-insensitive: ci kelvin",
    ),
    // ACCEPTED: query_string on the field finds the lines; stock finds none (it does not take the wildcard path).
    ("search-other.json", "query_string"),
    // ACCEPTED: `normalizer` is refused here (400). Stock lowercases the value at index time and the pattern of
    // term, match, prefix, wildcard and regexp at query time (not `terms`), and `docvalue_fields` shows the lowercased value.
    // ACCEPTED: stock's terms aggregation on the field reports bucket counts beyond the document count
    // (sum_other_doc_count 42,980 over 2,000 documents), so it is refused here with the cardinality aggregation.
    ("refusals.json", "terms aggregation"),
    ("refusals.json", "cardinality aggregation"),
    // ACCEPTED: the replay re-serialises a document with its keys sorted, so a parse error reports another column.
    ("mapping.json", "second-value: bulk"),
    ("mapping.json", "normalizer: create"),
    ("mapping.json", "normalizer: term"),
    ("mapping.json", "normalizer: wildcard"),
    ("mapping.json", "normalizer: prefix"),
    ("mapping.json", "normalizer: regexp"),
    ("mapping.json", "normalizer: docvalue_fields"),
    // ACCEPTED: stock answers range and sort with its own placeholder error (TODO, a 500 for sort), ours is a 400 that names the field.
    // TO CLOSE with aggregations: field_caps reports aggregatable false.
    ("refusals.json", "range"),
    ("refusals.json", "sort"),
    ("refusals.json", "field_caps"),
];

#[test]
fn wildcard_field_matches_recorded_stock_except_known_gaps() {
    let mut unexpected = Vec::new();
    let mut fixed = Vec::new();
    let mut seen = Vec::new();
    for name in [
        "search-wildcard.json",
        "search-other.json",
        "search-after-changes.json",
        "refusals.json",
        "mapping.json",
    ] {
        for failed in replay_wildcard(name) {
            let step = failed
                .split(" / ")
                .nth(1)
                .and_then(|s| s.split(": Failed").next())
                .unwrap_or("")
                .to_string();
            if KNOWN_GAPS.contains(&(name, step.as_str())) {
                seen.push((name, step));
            } else {
                unexpected.push(format!("{name}: {failed}"));
            }
        }
    }
    for (file, step) in KNOWN_GAPS {
        if !seen.iter().any(|(f, s)| f == file && s == step) {
            fixed.push(format!("{file}: {step}"));
        }
    }
    assert!(
        unexpected.is_empty(),
        "new differences from stock:\n{}",
        unexpected.join("\n")
    );
    assert!(
        fixed.is_empty(),
        "listed gaps now match stock, delete their rows:\n{}",
        fixed.join("\n")
    );
}

#[test]
#[ignore = "diagnostic"]
fn show_search_differences() {
    for name in [
        "search-wildcard.json",
        "search-other.json",
        "search-after-changes.json",
        "refusals.json",
        "mapping.json",
    ] {
        let failed = replay_wildcard(name);
        eprintln!("== {name}: {} differ", failed.len());
        for f in &failed {
            eprintln!("{f}");
        }
    }
}
