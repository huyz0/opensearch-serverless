//! docs/specs/query-percolate-shortcut AC-1 and AC-2: the candidates that
//! hold `complete` split off for the shortcut, over stored segments built
//! in memory. Compiled only under `#[cfg(test)]`.

use super::{Candidates, Part, STORED, Stored, candidates_over, split_over, stored_source, t};

#[test]
fn the_shortcut_splits_off_the_candidates_that_hold_complete() {
    let stored = [
        // 0: complete, a candidate.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
        // 1: partial, a candidate.
        Stored {
            results: &["partial"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
        // 2: match_all, verified: failed and complete.
        Stored {
            results: &["failed", "complete"],
            terms: vec![],
            msm: Some(0),
        },
        // 3: failed.
        Stored {
            results: &["failed"],
            terms: vec![],
            msm: None,
        },
        // 4: complete but not a candidate.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "fox")],
            msm: Some(1),
        },
        // 5: complete, a candidate, deleted.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
        // 6: complete, a candidate after the unverified ones.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
        // 7: complete but not a candidate, just before a partial one.
        Stored {
            results: &["complete"],
            terms: vec![t("t", "fox")],
            msm: Some(1),
        },
        // 8: partial, a candidate.
        Stored {
            results: &["partial"],
            terms: vec![t("t", "brown")],
            msm: Some(1),
        },
    ];
    let sources: Vec<String> = stored.iter().map(stored_source).collect();
    let doc = [r#"{"t":"brown"}"#.to_owned()];
    let parts: [Part<'_>; 1] = [(STORED, &sources, &[5])];
    let [split] = <[Candidates; 1]>::try_from(split_over(&parts, &doc, true)).expect("one");
    assert_eq!(split.verified(), [0, 2, 6]);
    assert_eq!(split.to_verify(), [1, 3, 8]);
    assert_eq!(candidates_over(&parts, &doc), [[0, 1, 2, 3, 6, 8]]);

    // A segment without extracted terms: `failed` alone, split the same way.
    let bare = r#"{"properties":{"q":{"properties":{"extraction_result":{"type":"keyword"}}}}}"#;
    let failed_only: Vec<String> = [
        r#"{"q":{"extraction_result":["failed","complete"]}}"#,
        r#"{"q":{"extraction_result":"failed"}}"#,
        r#"{"q":{"extraction_result":"complete"}}"#,
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let [split] = <[Candidates; 1]>::try_from(split_over(&[(bare, &failed_only, &[])], &doc, true))
        .expect("one");
    assert_eq!((split.verified(), split.to_verify()), (&[0][..], &[1][..]));

    // A Java segment with range extractions: every live one, none verified.
    let ranged = r#"{"properties":{"q":{"properties":{
        "extraction_result":{"type":"keyword"},
        "extracted_terms":{"type":"keyword"},
        "minimum_should_match_field":{"type":"long"},
        "range_field":{"type":"keyword"}}}}}"#;
    let mut with_range = sources.clone();
    with_range[0] = with_range[0].replacen("{\"q\":{", "{\"q\":{\"range_field\":\"r\",", 1);
    let [split] =
        <[Candidates; 1]>::try_from(split_over(&[(ranged, &with_range, &[])], &doc, true))
            .expect("one");
    assert_eq!(split.verified, 0);
    assert_eq!(split.docs, (0..9).collect::<Vec<_>>());
}
