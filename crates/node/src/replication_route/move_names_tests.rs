use super::*;

use super::super::move_record::Named;
use super::super::move_record::{Progress, take};

fn frozen() -> Entry {
    Entry {
        lo: 0,
        hi: 9,
        source: "a".into(),
        target: "b".into(),
        run: "r1".into(),
        step: Step::Frozen,
        start_epoch: 1,
        started_ms: 1,
        frozen_ms: Some(2),
        flip_epoch: None,
        flip_ms: None,
        ended_ms: None,
        retire: Progress::default(),
        names: Manifest::default(),
    }
}

#[test]
fn the_last_part_closes_the_list() {
    let mut entry = frozen();
    // Parts before the last are not recorded.
    assert_eq!(
        may_post(&entry, "r1", 0, false).unwrap(),
        Manifest::default()
    );
    assert_eq!(
        may_post(&entry, "r1", 1, false).unwrap(),
        Manifest::default()
    );
    entry.names = may_post(&entry, "r1", 2, true).unwrap();
    assert_eq!(
        entry.names,
        Manifest {
            parts: 3,
            done: true
        }
    );
    // Closed: the last asked again is answered; no other part is.
    assert_eq!(may_post(&entry, "r1", 2, true).unwrap(), entry.names);
    assert!(
        may_post(&entry, "r1", 1, true)
            .unwrap_err()
            .contains("at part 2")
    );
    assert!(may_post(&entry, "r1", 0, false).is_err());
    assert!(may_post(&entry, "r1", 3, false).is_err());
}

#[test]
fn only_the_run_driving_a_frozen_move_posts_names() {
    let entry = frozen();
    assert!(
        may_post(&entry, "r2", 0, false)
            .unwrap_err()
            .contains("driven by run [r1]")
    );
    for step in [
        Step::Moving,
        Step::Flipped,
        Step::Retiring,
        Step::CallingOff,
    ] {
        let mut other = entry.clone();
        other.step = step;
        assert!(
            may_post(&other, "r1", 0, false)
                .unwrap_err()
                .contains("frozen")
        );
    }
}

#[test]
fn another_run_before_the_flip_drops_the_list_after_it_keeps_it() {
    let named = Named {
        lo: 0,
        hi: 9,
        source: "a",
        target: "b",
        run: "r2",
    };
    let mut entry = frozen();
    entry.names = Manifest {
        parts: 2,
        done: true,
    };
    let mut open = vec![entry.clone()];
    take(&mut open, &named, 1, 3).unwrap();
    assert_eq!(open[0].names, Manifest::default());
    entry.step = Step::Flipped;
    let mut open = vec![entry.clone()];
    take(&mut open, &named, 1, 3).unwrap();
    assert_eq!(open[0].names, entry.names);
    // The same run taking it again keeps it.
    let mut entry = frozen();
    entry.names = Manifest {
        parts: 1,
        done: true,
    };
    let mut open = vec![entry.clone()];
    take(&mut open, &Named { run: "r1", ..named }, 1, 3).unwrap();
    assert_eq!(open[0].names, entry.names);
}

#[test]
fn a_retire_cursor_names_a_part_only_by_its_prefix() {
    assert_eq!(part_of(None), Some(0));
    assert_eq!(part_of(Some("part:7")), Some(7));
    for catalog in ["7", "2024", "tenant-1_x", "part:x"] {
        assert_eq!(part_of(Some(catalog)), None, "{catalog}");
    }
}

#[test]
fn a_body_names_one_to_a_thousand_names() {
    assert_eq!(
        names_of(br#"{"names":["t-1_x","t-1_y"]}"#).unwrap(),
        ["t-1_x", "t-1_y"]
    );
    for bad in [
        &br#"{"names":[]}"#[..],
        br#"{"names":[""]}"#,
        br#"{"names":[1]}"#,
        br#"{"names":["a\nb"]}"#,
        br#"{"other":["a"]}"#,
        b"not json",
    ] {
        assert!(names_of(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
    let long = format!(r#"{{"names":["{}"]}}"#, "x".repeat(MAX_NAME_BYTES + 1));
    assert!(names_of(long.as_bytes()).is_err());
    let many: Vec<String> = (0..=PART_NAMES).map(|n| format!("\"n{n}\"")).collect();
    let many = format!(r#"{{"names":[{}]}}"#, many.join(","));
    assert!(names_of(many.as_bytes()).is_err());
    // The longest body, every name escaped, is within its bound.
    let escaped = format!("\"{}\"", "\\u0001".repeat(MAX_NAME_BYTES));
    let longest = vec![escaped; PART_NAMES].join(",");
    assert!(format!(r#"{{"names":[{longest}]}}"#).len() <= BODY_BYTES);
}
